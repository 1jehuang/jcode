//! Text message framing and corrections for streamed provider responses.

use super::{ApiEvent, BridgeState, NEXT_TEXT_ID, Ordering, ServerFrame};

impl BridgeState {
    pub(super) fn text_message_id(&mut self) -> String {
        if let Some(id) = &self.text_message_id {
            return id.clone();
        }
        let id = format!("text-{}", NEXT_TEXT_ID.fetch_add(1, Ordering::Relaxed));
        self.text_message_id = Some(id.clone());
        self.text_attempt.push((id.clone(), String::new(), false));
        id
    }

    pub(super) fn finish_text(&mut self) -> Vec<ServerFrame> {
        let Some(id) = self.text_message_id.take() else {
            return vec![];
        };
        let Some((_, text, done)) = self.text_attempt.iter_mut().find(|(key, _, _)| key == &id)
        else {
            return vec![];
        };
        if text.is_empty() || *done {
            return vec![];
        }
        *done = true;
        vec![ServerFrame::event(ApiEvent::TextDone {
            session_id: self.session_id.clone().unwrap_or_default(),
            message_id: Some(id),
        })]
    }

    pub(super) fn replace_text_suffix(
        &mut self,
        old_text: &str,
        new_text: &str,
    ) -> Vec<ServerFrame> {
        if old_text.is_empty() {
            return vec![];
        }
        // Citation annotations arrive at output_item.done, immediately before
        // TextDone. Correct only the active message, never redistribute text
        // across earlier messages using their pre-correction byte lengths.
        let Some(id) = self.text_message_id.as_ref() else {
            return vec![];
        };
        let Some((_, text, _)) = self.text_attempt.iter_mut().find(|(key, _, _)| key == id) else {
            return vec![];
        };
        let Some(prefix) = text.strip_suffix(old_text) else {
            return vec![];
        };
        if old_text == new_text {
            return vec![];
        }
        let prefix_len = prefix.len();
        text.truncate(prefix_len);
        text.push_str(new_text);
        vec![ServerFrame::event(ApiEvent::TextReplace {
            session_id: self.session_id.clone().unwrap_or_default(),
            message_id: Some(id.clone()),
            text: text.clone(),
        })]
    }

    pub(super) fn replace_text(&mut self, replacement: &str) -> Vec<ServerFrame> {
        // Legacy replacements cover the entire provider response, including
        // text messages already closed by output_item.done. Distribute the
        // replacement over those boundaries, retracting truncated messages.
        if self.text_attempt.is_empty() && !replacement.is_empty() {
            self.text_message_id();
        }
        let count = self.text_attempt.len();
        let mut remaining = replacement;
        let mut frames = Vec::new();
        for (index, (id, text, done)) in self.text_attempt.iter_mut().enumerate() {
            let mut len = if index + 1 == count {
                remaining.len()
            } else {
                text.len().min(remaining.len())
            };
            while !remaining.is_char_boundary(len) {
                len -= 1;
            }
            let next = &remaining[..len];
            remaining = &remaining[len..];
            if text != next {
                *text = next.to_string();
                frames.push(ServerFrame::event(ApiEvent::TextReplace {
                    session_id: self.session_id.clone().unwrap_or_default(),
                    message_id: Some(id.clone()),
                    text: text.clone(),
                }));
            }
            // Wrapped-tool recovery can restore a suffix after MessageEnd,
            // including text that was empty (and therefore never framed) at
            // its original boundary. Complete it without duplicating markers
            // for previously completed messages corrected in place.
            if !text.is_empty()
                && !*done
                && (self.text_response_ended || self.text_message_id.as_ref() != Some(id))
            {
                *done = true;
                frames.push(ServerFrame::event(ApiEvent::TextDone {
                    session_id: self.session_id.clone().unwrap_or_default(),
                    message_id: Some(id.clone()),
                }));
            }
        }
        if self.text_response_ended {
            self.text_message_id = None;
        }
        frames
    }
}
