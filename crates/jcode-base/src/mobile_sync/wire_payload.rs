use super::*;

#[path = "thumbnail_identity.rs"]
mod thumbnail_identity;

#[path = "thumbnail_half.rs"]
mod thumbnail_half;

#[cfg(test)]
#[path = "thumbnail_pipeline_tests.rs"]
mod pipeline_tests;

#[cfg(test)]
#[path = "wire_payload_tests.rs"]
mod tests;

const MAX_ATTACHMENTS: usize = 4;
const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
pub(super) const MAX_VIDEO_BASE64: usize = MAX_ATTACHMENT_BYTES.div_ceil(3) * 4;

/// Convert stored messages into the mobile wire format. One stored message
/// becomes at most one wire message; `seq` is the stored index so uploads are
/// stable and idempotent.
pub fn wire_messages(session: &Session, start: usize) -> Vec<WireMessage> {
    wire_range(
        &session.messages[start.min(session.messages.len())..],
        start,
    )
    .collect()
}

pub(super) fn wire_range(
    messages: &[crate::session::StoredMessage],
    offset: usize,
) -> impl Iterator<Item = WireMessage> + '_ {
    render_range(messages, offset, true)
}

/// Never consult external files for an unvalidated snapshot. A complete
/// image destination invalidates the speculative read, even if missing.
pub(super) fn projected_row(
    message: &crate::session::StoredMessage,
    seq: usize,
) -> Option<Option<WireMessage>> {
    let row = render_range(std::slice::from_ref(message), seq, false).next();
    if incremental_cache::external_images(row.as_slice()) {
        return None;
    }
    Some(row)
}

fn render_range(
    messages: &[crate::session::StoredMessage],
    offset: usize,
    resolve_images: bool,
) -> impl Iterator<Item = WireMessage> + '_ {
    messages
        .iter()
        .enumerate()
        .filter_map(move |(index, message)| {
            // Match desktop history visibility, including images accompanying
            // model-only generated-image visual context reminders.
            if message
                .content
                .iter()
                .find_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.trim_start()),
                    _ => None,
                })
                .is_some_and(|text| text.starts_with("<system-reminder>"))
            {
                return None;
            }
            let mut images = indexed_thumbnails(&message.content);
            let mut text = BoundedText::new(MAX_TEXT_CHARS);
            let mut has_parts = false;
            let mut is_tool_result = false;
            let mut has_video = false;
            for block in &message.content {
                // Roles and attachments still matter after the text limit.
                if matches!(block, ContentBlock::ToolResult { .. }) {
                    is_tool_result = true;
                }
                has_video |= matches!(block, ContentBlock::Video { .. });
                if text.truncated {
                    continue;
                }
                let part = match block {
                    ContentBlock::Text { text, .. }
                        if !text.trim_start().is_empty()
                            && !text.trim_start().starts_with("<system-reminder>") =>
                    {
                        std::borrow::Cow::Borrowed(text.as_str())
                    }
                    ContentBlock::ToolUse { name, input, .. } => {
                        if has_parts {
                            text.push("\n\n");
                        }
                        append_tool_summary(&mut text, name, input);
                        has_parts = true;
                        continue;
                    }
                    ContentBlock::Video { .. } => std::borrow::Cow::Borrowed("[Video]"),
                    ContentBlock::ToolResult { content, .. } => {
                        std::borrow::Cow::Owned(truncate(content, MAX_TOOL_RESULT_CHARS))
                    }
                    _ => continue,
                };
                if has_parts {
                    text.push("\n\n");
                }
                text.push(&part);
                has_parts = true;
            }
            if !has_parts && images.is_empty() {
                return None;
            }
            let role = if is_tool_result {
                "tool"
            } else {
                match crate::session::display_role(message) {
                    "user" | "jarvis_user" => "user",
                    "assistant" => "assistant",
                    _ => "system",
                }
            };
            let structured = structured_tools(&message.content);
            let (display_text, tool_calls, tool_results) = match structured {
                Some((prose, calls, results)) => (Some(prose), calls, results),
                None => (None, Vec::new(), Vec::new()),
            };
            if resolve_images && role == "assistant" && images.len() < MAX_ATTACHMENTS {
                images.extend(
                    generated_images(&text.text)
                        .into_iter()
                        .take(MAX_ATTACHMENTS - images.len())
                        .map(|image| (message.content.len(), image)),
                );
            }
            let mut wire = WireMessage {
                seq: offset + index,
                role,
                display_text,
                tool_calls,
                tool_results,
                images: Vec::new(),
                text: text.text,
                created_at: message.timestamp.map(|t| t.to_rfc3339()),
            };
            if has_video && matches!(role, "user" | "assistant" | "tool") {
                add_videos(&wire, &message.content, &mut images);
            }
            wire.images = images.into_iter().map(|(_, image)| image).collect();
            Some(wire)
        })
}

pub(super) fn message_chunks(messages: &[WireMessage], row_limit: usize) -> Vec<&[WireMessage]> {
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut bytes = 0;
    for (index, message) in messages.iter().enumerate() {
        let size = serialized_byte_len(message).unwrap_or(0);
        if index > start && (bytes + size > 3 * 1024 * 1024 || index - start >= row_limit) {
            chunks.push(&messages[start..index]);
            start = index;
            bytes = 0;
        }
        bytes += size;
    }
    if start < messages.len() {
        chunks.push(&messages[start..]);
    }
    chunks
}

// Keep cache invalidation and the renderer on the exact same grammar. A
// bare Rust macro like vec![...] is not an external dependency. A complete
// destination, even a missing file, always requires a fresh render.
pub(super) fn image_destinations(text: &str) -> impl Iterator<Item = &str> {
    text.split("![").skip(1).take(64).filter_map(|fragment| {
        let (_, destination) = fragment.split_once("](")?;
        Some(destination.split_once(')')?.0)
    })
}

// Only explicit markdown image destinations under the generated-image store
// are eligible. Canonicalization rejects traversal and symlink escapes.
pub(super) fn generated_images(text: &str) -> Vec<WireImage> {
    let mut fragments = image_destinations(text).peekable();
    // No destination means no filesystem work, even for long prose histories.
    // Reuse this iterator so the text prefix is not scanned a second time.
    if fragments.peek().is_none() {
        return Vec::new();
    }
    let Ok(root) =
        storage::jcode_dir().and_then(|p| Ok(p.join("generated-images").canonicalize()?))
    else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut images = Vec::new();
    for destination in fragments {
        let path = Path::new(destination.trim().trim_start_matches("file://"));
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if !path.starts_with(&root) || !seen.insert(path.clone()) {
            continue;
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Do not follow a file swapped to a symlink after canonicalization,
            // and never let a special file block the transcript sync worker.
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let Ok(file) = options.open(&path) else {
            continue;
        };
        let Ok(meta) = file.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
            continue;
        }
        if let Some(thumbnail) = image_thumbnail(std::io::BufReader::new(file)) {
            images.push(thumbnail);
        }
        if images.len() == MAX_ATTACHMENTS {
            break;
        }
    }
    images
}

#[cfg(test)]
pub(super) fn attached_images(blocks: &[ContentBlock]) -> Vec<WireImage> {
    indexed_thumbnails(blocks)
        .into_iter()
        .map(|(_, image)| image)
        .collect()
}

// ToolOutput images are persisted as Image blocks following their ToolResult,
// exactly like user attachments. Never resolve attachment data as a local path.
fn indexed_thumbnails(blocks: &[ContentBlock]) -> Vec<(usize, WireImage)> {
    let mut images = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        let ContentBlock::Image { media_type, data } = block else {
            continue;
        };
        if !matches!(
            media_type.as_str(),
            "image/jpeg" | "image/png" | "image/webp" | "image/gif"
        ) || data.len() > 4 * (16 * 1024 * 1024_usize).div_ceil(3)
        {
            continue;
        }
        if let Some(image) = thumbnail_cache::attachment_thumbnail(data) {
            images.push((index, image));
            if images.len() == MAX_ATTACHMENTS {
                break;
            }
        }
    }
    images
}

// Existing inline and generated thumbnails take priority. Insert clips in block
// order only if they fit intact. The text retains [Video] even on older clients.
fn add_videos(wire: &WireMessage, blocks: &[ContentBlock], images: &mut Vec<(usize, WireImage)>) {
    // Count escaped text and structured tools once, not the base64 blobs.
    // Reserve room for four attachment envelopes and the API's default fields
    // (empty tool arrays, null display text and a normalized timestamp).
    let Ok(message_bytes) = serialized_byte_len(wire) else {
        return;
    };
    let mut encoded = (1800 * 1024_usize - 512).saturating_sub(message_bytes);
    let mut decoded = MAX_ATTACHMENT_BYTES;
    images.retain(|(_, thumbnail)| {
        // Our JPEG encoder always emits standard padded base64. Count the
        // original bytes without decoding or allocating a second thumbnail.
        let data = &thumbnail.data;
        if data.len() > encoded {
            return false;
        }
        encoded -= data.len();
        let padding = data.ends_with('=') as usize + data.ends_with("==") as usize;
        decoded -= data.len() / 4 * 3 - padding;
        true
    });
    for (index, block) in blocks.iter().enumerate() {
        if images.len() == MAX_ATTACHMENTS {
            break;
        }
        let ContentBlock::Video { media_type, data } = block else {
            continue;
        };
        let mime = match media_type.as_str() {
            "video/mp4" | "video/webm" | "video/quicktime" => media_type.as_str(),
            "video/mov" => "video/quicktime",
            _ => continue,
        };
        if data.len() > encoded || data.len() > decoded.div_ceil(3) * 4 {
            continue;
        }
        let Ok(size) = crate::message::video::decode(mime, data).map(|bytes| bytes.len()) else {
            continue;
        };
        if size > decoded {
            continue;
        }
        decoded -= size;
        encoded -= data.len();
        let position = images.partition_point(|(i, _)| *i < index);
        let video = WireImage {
            media_type: mime.into(),
            data: data.clone(),
        };
        images.insert(position, (index, video));
    }
}

pub(super) fn image_thumbnail(reader: impl std::io::BufRead + std::io::Seek) -> Option<WireImage> {
    use base64::Engine;
    let mut reader = match image::ImageReader::new(reader).with_guessed_format() {
        Ok(reader) => reader,
        Err(error) => {
            crate::logging::debug(&format!("Cannot identify mobile thumbnail format: {error}"));
            return None;
        }
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut thumbnail = match reader.decode() {
        Ok(image) => thumbnail_identity::thumbnail_rgb(image),
        Err(error) => {
            crate::logging::debug(&format!("Cannot decode mobile thumbnail: {error}"));
            return None;
        }
    };
    loop {
        let mut bytes = Vec::new();
        if let Err(error) = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 75)
            .encode_image(&thumbnail)
        {
            crate::logging::debug(&format!("Cannot encode mobile thumbnail: {error}"));
            return None;
        }
        if bytes.len() <= MAX_ATTACHMENT_BYTES / MAX_ATTACHMENTS {
            return Some(WireImage {
                media_type: "image/jpeg".into(),
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            });
        }
        thumbnail = thumbnail_half::half(&thumbnail);
    }
}
