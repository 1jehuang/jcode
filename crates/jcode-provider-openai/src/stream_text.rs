//! Responses sends text, annotations and snapshots independently. Keep raw text
//! for character offsets and only use the visible text for suffix corrections.

use super::{ResponseSseEvent, StreamEvent, Value};
use crate::citations::{omit_markers, render_annotated_text, visible_delta};
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
struct Part {
    text: String,
    annotations: Vec<Value>,
}

impl Part {
    fn annotate(&mut self, annotation: &Value) {
        if annotation["type"] != "url_citation" {
            return;
        }
        // A completed snapshot may repeat the event with a useful title.
        if let Some(previous) = self.annotations.iter_mut().find(|a| {
            a["url"] == annotation["url"]
                && a["start_index"] == annotation["start_index"]
                && a["end_index"] == annotation["end_index"]
        }) {
            if annotation["title"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                *previous = annotation.clone();
            }
        } else {
            self.annotations.push(annotation.clone());
        }
    }

    fn snapshot(&mut self, text: Option<&Value>, annotations: Option<&Value>) {
        if let Some(text) = text.and_then(Value::as_str) {
            // Don't apply offsets to a different string or replace streamed
            // prose with a stale snapshot.
            if self.text.is_empty() {
                self.text.push_str(text);
            } else if self.text != text {
                return;
            }
        }
        if let Some(annotations) = annotations.and_then(Value::as_array) {
            for annotation in annotations {
                self.annotate(annotation);
            }
        }
    }
}

/// Per-response state shared by the SSE and WebSocket parsers. A completed
/// message remains eligible for late annotations only until the next item.
#[derive(Default)]
pub struct ResponseText {
    item_id: Option<String>,
    output_index: Option<u64>,
    parts: BTreeMap<u64, Part>,
    visible: String,
    held: String,
    closed: bool,
    pub(super) boundary: VecDeque<StreamEvent>,
}

impl ResponseText {
    fn matches(&self, id: Option<&str>, index: Option<u64>) -> bool {
        !matches!((self.item_id.as_deref(), id), (Some(a), Some(b)) if a != b)
            && !matches!((self.output_index, index), (Some(a), Some(b)) if a != b)
    }

    pub(super) fn delta(&mut self, event: ResponseSseEvent) -> Option<StreamEvent> {
        let delta = event.delta.filter(|s| !s.is_empty())?;
        if self.closed
            || (!self.matches(event.item_id.as_deref(), event.output_index)
                && self.visible.is_empty())
        {
            *self = Self::default();
        }
        if self.item_id.is_none() {
            self.item_id = event.item_id;
        }
        self.output_index = self.output_index.or(event.output_index);
        self.parts
            .entry(
                event
                    .content_index
                    .as_ref()
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            )
            .or_default()
            .text
            .push_str(&delta);
        let delta = visible_delta(&mut self.held, delta);
        self.visible.push_str(&delta);
        (!delta.is_empty()).then_some(StreamEvent::TextDelta(delta))
    }

    pub(super) fn metadata(&mut self, event: ResponseSseEvent) {
        if !self.matches(event.item_id.as_deref(), event.output_index) {
            return;
        }
        let index = match event.content_index {
            Some(index) => match index.as_u64() {
                Some(index) => index,
                None => return,
            },
            None => 0,
        };
        self.item_id = self.item_id.take().or(event.item_id);
        self.output_index = self.output_index.or(event.output_index);
        let part = self.parts.entry(index).or_default();
        if let Some(annotation) = event.annotation {
            part.annotate(&annotation);
        }
        if let Some(snapshot) = event.part
            && matches!(
                snapshot.get("type").and_then(Value::as_str),
                Some("output_text" | "text")
            )
        {
            part.snapshot(snapshot.get("text"), snapshot.get("annotations"));
        } else {
            part.snapshot(event.text.as_ref(), event.annotations.as_ref());
        }
    }

    fn snapshot(&mut self, item: &Value) {
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            return;
        };
        // Some compatible endpoints omit content_index on every delta. Use
        // the supplied part boundaries only if the original text agrees.
        if parts.len() > 1
            && self.parts.len() == 1
            && let Some(part) = self.parts.get(&0)
            && part.text
                == parts
                    .iter()
                    .filter_map(|p| p.get("text")?.as_str())
                    .collect::<String>()
        {
            self.parts.clear();
        }
        for (i, part) in parts.iter().enumerate() {
            if matches!(
                part.get("type").and_then(Value::as_str),
                Some("output_text" | "text")
            ) {
                self.parts
                    .entry(i as u64)
                    .or_default()
                    .snapshot(part.get("text"), part.get("annotations"));
            }
        }
    }

    pub(super) fn message(&mut self, item: &Value) -> Option<StreamEvent> {
        if self.closed {
            *self = Self::default();
        }
        let id = item.get("id").and_then(Value::as_str);
        if !self.matches(id, None) {
            for part in self.parts.values_mut() {
                part.annotations.clear();
            }
        }
        self.item_id = id.map(str::to_owned).or(self.item_id.take());
        self.snapshot(item);
        self.closed = true;
        self.render()
    }

    pub(super) fn has_markers(&self) -> bool {
        self.parts
            .values()
            .any(|part| part.text.contains('\u{e200}'))
    }

    pub(super) fn finish(&mut self, response: Option<&Value>, pending: &mut VecDeque<StreamEvent>) {
        let mut message = std::mem::take(self);
        self.closed = message.closed;
        // The final response may carry the only annotations. Read it before
        // raw replay capture takes ownership of the provider's output array.
        if !(message.closed && message.parts.is_empty())
            && let Some(output) = response
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
            && let Some((_, item)) = output.iter().enumerate().rev().find(|(i, item)| {
                item.get("type").and_then(Value::as_str) == Some("message")
                    && matches!(
                        item.get("role").and_then(Value::as_str),
                        None | Some("assistant")
                    )
                    && message.matches(item.get("id").and_then(Value::as_str), Some(*i as u64))
            })
        {
            let only_snapshot = message.parts.is_empty();
            message.snapshot(item);
            if only_snapshot && !message.has_markers() {
                // A terminal envelope is not a second source of ordinary text.
                return;
            }
        }
        pending.extend(message.render());
        pending.append(&mut message.boundary);
    }

    /// Compare a transcript's rendered message with the provider's raw item
    /// without rewriting the output kept for WebSocket continuation.
    pub fn rendered_message(item: &Value) -> String {
        let mut message = Self::default();
        message.snapshot(item);
        message.rendered()
    }

    fn rendered(&self) -> String {
        let mut rendered = String::new();
        for part in self.parts.values() {
            if part.annotations.is_empty() {
                rendered.push_str(&part.text);
            } else if !part.text.is_empty() {
                let annotations = Value::Array(part.annotations.clone());
                rendered.push_str(&render_annotated_text(&part.text, Some(&annotations)));
            }
        }
        // Unannotated parts may split a marker or Markdown code span.
        if rendered.contains('\u{e200}') {
            omit_markers(&rendered)
        } else {
            rendered
        }
    }

    fn render(&mut self) -> Option<StreamEvent> {
        if self.parts.len() == 1
            && self.parts.values().all(|part| {
                part.annotations.is_empty()
                    && part.text == self.visible
                    && !part.text.contains('\u{e200}')
            })
        {
            return None;
        }
        let rendered = self.rendered();
        if rendered == self.visible {
            return None;
        }
        let old_text = std::mem::replace(&mut self.visible, rendered);
        if let Some(suffix) = self.visible.strip_prefix(&old_text) {
            Some(StreamEvent::TextDelta(suffix.to_owned()))
        } else {
            Some(StreamEvent::TextSuffixReplace {
                old_text,
                new_text: self.visible.clone(),
            })
        }
    }
}
