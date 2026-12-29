//! Shared attachment handling. `images` on older transports is a sequence of
//! (MIME, standard base64) pairs. Never turn a video into an image or a URL.
use super::{ContentBlock, Message, Role};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{io::Read, path::Path, sync::Arc};

mod decoder;
pub use jcode_provider_core::recovery::PreviewUnavailable;

/// Media decoding belongs to the submitting client, never the shared gateway.
/// The request holds only the reader for this turn, not a process-wide cache.
#[async_trait::async_trait]
pub trait Reader: Send + Sync {
    /// `None` requests a bounded preview for Codex, which lacks video_read.
    async fn sample(&self, mime: &str, data: &str, call: Option<&Value>) -> Result<Value>;
}

tokio::task_local! {
    pub static SUBMITTER: Arc<dyn Reader>;
}

pub struct Local;

#[async_trait::async_trait]
impl Reader for Local {
    async fn sample(&self, mime: &str, data: &str, call: Option<&Value>) -> Result<Value> {
        let bytes = decode(mime, data)?;
        if let Some(call) = call {
            return match decoder::read(&bytes, call).await {
                // Only a read accepts a diagnostic receipt. A metadata result
                // must contain real measurements, never prose or placeholders.
                Err(err) if !decoder::dependency_error(&err) => {
                    ensure!(call["type"] == "video_read_call", METADATA_ERROR);
                    Ok(Value::String(err.to_string()))
                }
                result => result,
            };
        }
        let frames = decoder::preview(&bytes).await?;
        ensure!(!frames.is_empty(), "Could not extract video preview frames");
        Ok(Value::Array(frames.into_iter().map(|(timestamp, jpeg)| {
            json!({"timestamp_seconds":timestamp, "image_url":format!("data:image/jpeg;base64,{jpeg}")})
        }).collect()))
    }
}

pub const METADATA_ERROR: &str = "Could not read video metadata on the submitting device. Check the file, try an H.264 MP4, or remove the attachment.";

/// Verify the exact inline shape at both the worker and provider boundaries.
/// Older submitting clients may return a decoder diagnostic instead.
pub fn valid_metadata(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == 5)
        && value["has_audio"].is_boolean()
        && ["width", "height"].iter().all(|key| {
            value[*key]
                .as_u64()
                .is_some_and(|n| (1..=4096).contains(&n))
        })
        && ["duration_seconds", "source_fps"].iter().all(|key| {
            value[*key]
                .as_f64()
                .is_some_and(|n| n.is_finite() && n > 0.0)
        })
}

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
/// A display notice, not an assistant message. Also used to label model input.
pub const PREVIEW: &str = "Codex video preview: sampled frames only, without audio";
/// Keep omission independent: another clip in the same request may have worked.
pub const PREVIEW_OMITTED: &str = "Jcode couldn't decode an optional video preview. Continuing without it. For visual review, share still frames or an H.264 MP4.";
const OVERSIZE: &str = "Video exceeds 16 MiB. Trim or compress it before attaching.";

/// The native Responses model family with client-executed video reads.
pub fn astra(model: &str) -> bool {
    let model = jcode_provider_core::model_id::canonical(model);
    model == "gpt-6.3-astra" || model.starts_with("gpt-6.3-astra-")
}

pub fn media_type(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => "video/mp4",
            "mov" => "video/quicktime",
            "3gp" => "video/3gpp",
            "webm" => "video/webm",
            "mkv" => "video/x-matroska",
            "avi" => "video/x-msvideo",
            "mpeg" | "mpg" => "video/mpeg",
            "flv" => "video/x-flv",
            "wmv" => "video/x-ms-wmv",
            _ => return None,
        },
    )
}

/// Reject mislabeled files (especially text/playlist files) before storage or
/// dispatch. This is a container signature check, not a codec or safety check.
fn validate_bytes(mime: &str, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= MAX_BYTES, OVERSIZE);
    let matches = match mime {
        "video/mp4" | "video/quicktime" | "video/mov" | "video/3gpp" => matches!(
            bytes.get(4..8),
            Some(b"ftyp" | b"moov" | b"wide" | b"mdat" | b"free")
        ),
        "video/webm" | "video/x-matroska" => bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        "video/avi" | "video/x-msvideo" => {
            bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"AVI ")
        }
        "video/mpeg" | "video/mpg" => matches!(bytes.get(..4), Some([0, 0, 1, 0xba | 0xb3])),
        "video/x-flv" => bytes.starts_with(b"FLV"),
        "video/wmv" | "video/x-ms-wmv" => {
            bytes.starts_with(&[0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11])
        }
        _ => anyhow::bail!("Unsupported video format. Try MP4, MOV, or WebM."),
    };
    ensure!(
        matches,
        "Invalid video: the container does not match its media type."
    );
    Ok(())
}

pub fn decode(mime: &str, data: &str) -> Result<Vec<u8>> {
    ensure!(data.len() <= MAX_BYTES.div_ceil(3) * 4, OVERSIZE);
    let bytes = STANDARD
        .decode(data)
        .context("Invalid base64 video attachment")?;
    validate_bytes(mime, &bytes)?;
    Ok(bytes)
}

pub fn validate(media_type: &str, data: &str) -> Result<()> {
    decode(media_type, data).map(drop)
}

/// Bound the read itself, not just the initial stat: the file can grow.
pub fn load(path: &Path) -> Result<(String, String)> {
    let mime = media_type(path).context("Unsupported video file extension")?;
    ensure!(path.is_file(), "Video attachment must be a regular file");
    let file = std::fs::File::open(path).context("Could not open video")?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Video attachment must be a regular file");
    ensure!(meta.len() <= MAX_BYTES as u64, OVERSIZE);
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    validate_bytes(mime, &bytes)?;
    Ok((mime.into(), STANDARD.encode(bytes)))
}

pub fn unsupported(model: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "The selected model or route ({model}) does not accept video. Choose GPT-6.3 Astra or a video-capable Gemini or OpenRouter model, or remove the attachment."
    )
}

/// Run on the real user message before adding transient prompt suffixes.
pub fn request_snapshot(
    messages: Vec<Message>,
    provider: &dyn jcode_provider_core::Provider,
) -> Result<Vec<Message>> {
    match for_provider(&messages, provider)? {
        std::borrow::Cow::Borrowed(_) => Ok(messages),
        std::borrow::Cow::Owned(filtered) => Ok(filtered),
    }
}

/// Check the *actual* route. Older clips must not make a session unusable
/// after a model switch, nor should an unsupported model see the raw bytes.
/// Leave persisted content alone so switching back restores access.
pub fn for_provider<'a>(
    messages: &'a [Message],
    provider: &dyn jcode_provider_core::Provider,
) -> Result<std::borrow::Cow<'a, [Message]>> {
    let mut output = std::borrow::Cow::Borrowed(messages);
    let mut fresh = true;
    let mut supported = None;
    for (i, message) in messages.iter().enumerate().rev() {
        let tool_result = message
            .content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolResult { .. }));
        for (j, block) in message.content.iter().enumerate() {
            let ContentBlock::Video { media_type, data } = block else {
                continue;
            };
            if !*supported.get_or_insert_with(|| provider.supports_video_input()) {
                if fresh && !tool_result {
                    return Err(unsupported(&provider.model()));
                }
                output.to_mut()[i].content[j] = ContentBlock::Text {
                    text: "[Video omitted: the selected model does not support video input.]"
                        .into(),
                    cache_control: None,
                };
            } else if fresh {
                validate(media_type, data)?;
            }
        }
        if message.role == Role::Assistant
            || (!tool_result && !message.is_internal_system_reminder())
        {
            fresh = false;
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_files_round_trip_without_becoming_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("screen capture.MP4");
        let bytes = b"\0\0\0\x18ftypisom\0\0\0\0isommp42";
        std::fs::write(&path, bytes).unwrap();
        let clip = load(&path).unwrap();
        assert_eq!(clip.0, "video/mp4");
        assert_eq!(decode(&clip.0, &clip.1).unwrap(), bytes);
        let msg =
            Message::user_with_images("watch", vec![("image/jpeg".into(), "abc".into()), clip]);
        let saved = serde_json::to_string(&msg).unwrap();
        let restored: Message = serde_json::from_str(&saved).unwrap();
        assert!(matches!(restored.content[0], ContentBlock::Image { .. }));
        assert!(
            matches!(&restored.content[1], ContentBlock::Video { media_type, data } if decode(media_type, data).unwrap() == bytes)
        );
    }

    #[test]
    fn video_files_reject_invalid_and_oversized_attachments() {
        assert!(validate("video/mp4", "%%%bad").is_err());
        assert!(validate("video/mp4", &STANDARD.encode(b"#EXTM3U\n")).is_err());
        assert!(validate("video/unknown", "AA==").is_err());
        assert!(validate("video/webm", &STANDARD.encode([0x1a, 0x45, 0xdf, 0xa3])).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.mov");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        assert!(load(&path).unwrap_err().to_string().contains("16 MiB"));
    }
}
