//! The gateway echoes tool receipts as text. Keep the photos and clips we sent
//! on this reverse connection until the owning call is checkpointed. Never
//! reopen a path from the model, the receipt, or an assistant Markdown link.
use crate::message::ToolCall;
use crate::tool::{Registry, ToolContext, ToolImage, ToolOutput, batch};
use std::collections::VecDeque;
use std::sync::Mutex;

#[derive(Default)]
pub(crate) struct ReceiptImages(Mutex<VecDeque<Pending>>);

struct Pending {
    id: String,
    output: String,
    images: Vec<ToolImage>,
    bytes: usize,
}

// An abandoned or unacknowledged call must not grow the client indefinitely.
const MAX_BYTES: usize = 24 * 1024 * 1024;
const MAX_PENDING: usize = 32;

impl ReceiptImages {
    pub(super) fn remember(&self, id: String, output: &ToolOutput) {
        if id.is_empty() {
            return;
        }
        let mut queue = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // Even a retry that now returns text must invalidate the old bytes.
        queue.retain(|entry| entry.id != id);
        if output.images.is_empty() || output.output.is_empty() {
            return;
        }
        // The model may receive a larger movie than the phone can display.
        // Validate each clip once, before counting or copying its base64.
        let mut videos = crate::session::RenderedVideoBudget::default();
        let images: Vec<_> = output
            .images
            .iter()
            .filter(|i| {
                (i.media_type.starts_with("image/") && !i.data.is_empty())
                    || videos.accept(&i.media_type, &i.data)
            })
            .collect();
        let bytes = id.len()
            + output.output.len()
            + images
                .iter()
                .map(|i| {
                    i.data.len() + i.media_type.len() + i.label.as_ref().map_or(0, String::len)
                })
                .sum::<usize>();
        if bytes > MAX_BYTES || images.is_empty() {
            return;
        }
        let mut size = bytes + queue.iter().map(|e| e.bytes).sum::<usize>();
        while size > MAX_BYTES || queue.len() >= MAX_PENDING {
            let Some(oldest) = queue.pop_front() else {
                // Never admit an over-budget entry if accounting is inconsistent.
                return;
            };
            size -= oldest.bytes;
        }
        queue.push_back(Pending {
            id,
            output: output.output.clone(),
            images: images.into_iter().cloned().collect(),
            bytes,
        });
    }

    pub(crate) fn take(&self, call: &ToolCall, receipt: &str) -> Vec<ToolImage> {
        let mut queue = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if queue.is_empty() {
            return Vec::new();
        }
        let mut images = Vec::new();
        let mut consume = |id: &str| {
            if let Some(index) = queue.iter().position(|entry| entry.id == id)
                && let Some(entry) = queue.remove(index)
                && receipt.contains(&entry.output)
            {
                images.extend(entry.images);
            }
        };
        match Registry::resolve_tool_name(&call.name) {
            "read" => consume(&call.id),
            "batch" => {
                // Batch dispatches each read separately. Match the same exact
                // indexed subcall IDs in input order, not completion order.
                let Some(calls) = call.input["tool_calls"].as_array() else {
                    return images;
                };
                for (i, child) in calls.iter().take(batch::MAX_PARALLEL).enumerate() {
                    let name = child
                        .get("tool")
                        .or_else(|| child.get("name"))
                        .and_then(|v| v.as_str());
                    if name.map(Registry::resolve_tool_name) != Some("read") {
                        continue;
                    }
                    consume(&ToolContext::subcall_id(
                        &call.id,
                        &batch::subcall_label(i, "read"),
                    ));
                }
            }
            _ => {}
        }
        images
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "read".into(),
            input: json!({}),
            intent: None,
            thought_signature: None,
        }
    }

    #[test]
    fn images_belong_to_one_worker_and_one_matching_receipt() {
        let pending = ReceiptImages::default();
        let photo = ToolOutput::new("Image: saved.png").with_image("image/png", "aQ==");
        let call = read("id");
        pending.remember(call.id.clone(), &photo);
        assert!(
            ReceiptImages::default()
                .take(&call, &photo.output)
                .is_empty()
        );
        assert!(pending.take(&read("other"), &photo.output).is_empty());
        assert!(pending.take(&call, "different result").is_empty());
        assert!(pending.take(&call, &photo.output).is_empty());
        pending.remember(call.id.clone(), &photo);
        pending.remember(call.id.clone(), &ToolOutput::new(&photo.output));
        assert!(pending.take(&call, &photo.output).is_empty());
        pending.remember(call.id.clone(), &photo);
        assert_eq!(pending.take(&call, &photo.output).len(), 1);
        assert!(pending.take(&call, &photo.output).is_empty());
    }

    #[test]
    fn only_displayable_clips_follow_the_matching_receipt() {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let pending = ReceiptImages::default();
        let call = read("clip");
        let mov = "AAAAGGZ0eXBxdCAg";
        let webm = "GkXfow==";
        let mut large = STANDARD.decode(mov).unwrap();
        large.resize(1024 * 1024 + 1, 0);
        let output = ToolOutput::new("read media")
            .with_image("video/mp4", STANDARD.encode(large))
            .with_image("video/webm", mov)
            .with_image("video/3gpp", mov)
            .with_image("video/quicktime", mov)
            .with_image("image/png", "aQ==")
            .with_image("video/webm", webm);
        pending.remember(call.id.clone(), &output);
        assert!(pending.take(&read("other"), &output.output).is_empty());
        let media = pending.take(&call, &output.output);
        assert_eq!(
            media
                .iter()
                .map(|i| (i.media_type.as_str(), i.data.as_str()))
                .collect::<Vec<_>>(),
            [
                ("video/quicktime", mov),
                ("image/png", "aQ=="),
                ("video/webm", webm)
            ]
        );
        assert!(pending.take(&call, &output.output).is_empty());
    }

    #[test]
    fn mixed_batch_selects_only_its_own_read_slots() {
        let pending = ReceiptImages::default();
        let call = ToolCall {
            name: "batch".into(),
            input: json!({"tool_calls":[{"tool":"bash"},{"name":"functions.read"}]}),
            ..read("parent")
        };
        for (parent, i, data) in [("parent", 0, "A"), ("other", 1, "B"), ("parent", 1, "C")] {
            let id = ToolContext::subcall_id(parent, &batch::subcall_label(i, "read"));
            pending.remember(id, &ToolOutput::new("image").with_image("image/png", data));
        }
        let photos = pending.take(&call, "--- [2] read ---\nimage");
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].data, "C");
    }

    #[test]
    fn unacknowledged_reads_evict_oldest_first() {
        let pending = ReceiptImages::default();
        let photo = ToolOutput::new("image").with_image("image/png", "aQ==");
        for id in 0..=MAX_PENDING {
            pending.remember(id.to_string(), &photo);
        }
        assert!(pending.take(&read("0"), "image").is_empty());
        assert_eq!(pending.take(&read("1"), "image").len(), 1);
        assert_eq!(
            pending.take(&read(&MAX_PENDING.to_string()), "image").len(),
            1
        );
    }
}
