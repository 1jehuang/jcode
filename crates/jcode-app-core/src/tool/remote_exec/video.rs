//! Private video RPC. Only the submitting device may run a media decoder.
//! This is deliberately not a registry tool or a member of ROUTED.
use super::*;
use crate::message::video::{
    Local, METADATA_ERROR, PreviewUnavailable, Reader, valid_metadata, validate,
};
use anyhow::ensure;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::json;
use std::time::Duration;

pub(super) const METHOD: &str = "__video_sample";
const UPGRADE: &str = "Hosted video requires a compatible submitting worker. Upgrade your Jcode client and reconnect.";
const INVALID: &str = "Invalid video sample from the submitting client.";
const MAX_SAMPLE_BYTES: usize = 10 * 1024 * 1024;
// Allow for both directions of the transport and the client's decoder limit.
const DEADLINE: Duration = Duration::from_secs(95);

pub(crate) struct RemoteVideoReader {
    pub(crate) scoped_session_id: String,
    pub(crate) submitting_client_env: Option<String>,
}

#[async_trait::async_trait]
impl Reader for RemoteVideoReader {
    async fn sample(&self, mime: &str, data: &str, call: Option<&Value>) -> Result<Value> {
        let origin = self
            .submitting_client_env
            .as_deref()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
            .context(UPGRADE)?;
        // The registry key includes the tenant. The bound reverse worker
        // knows only the original session ID, never the tenant namespace.
        let (_, session) = self
            .scoped_session_id
            .split_once("::")
            .filter(|(tenant, id)| !tenant.is_empty() && !id.is_empty() && !id.contains(':'))
            .context("Video requires a scoped submitting session")?;
        let client = submitting_worker(&self.scoped_session_id, origin)?
            .context("Reconnect the submitting Jcode client to read video in this session.")?;
        validate(mime, data)?;
        check_call(call)?;
        let mut request = client.submit(Frame::Call {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: METHOD.into(),
            bash_terminal_v1: None,
            outer_handoff: false,
            input: json!({"mime": mime, "data": data, "call": call}),
            session_id: session.to_owned(),
            message_id: String::new(),
            tool_call_id: String::new(),
            working_dir: None,
        })?;
        // No detached waiters: dropping this future (or missing the deadline)
        // drops the exact transport::Request, sending Cancel to this worker.
        let Frame::Result {
            metadata, error, ..
        } = request.recv(DEADLINE).await?
        else {
            anyhow::bail!(INVALID);
        };
        // Do not echo arbitrary worker output, frame data or diagnostics into
        // provider errors. Legacy workers reject unknown calls as ordinary tools.
        if let Some(error) = error {
            if error.contains("does not run in the execution environment")
                || error.contains("unknown tool")
            {
                anyhow::bail!(UPGRADE);
            }
            if let Some(cause) = PreviewUnavailable::from_diagnostic(&error) {
                if call.is_none() {
                    return Err(cause.into());
                }
                anyhow::bail!(cause.diagnostic());
            }
            if error == METADATA_ERROR {
                anyhow::bail!(METADATA_ERROR);
            }
            anyhow::bail!(
                "The submitting client could not read this video. Check the file and reconnect that device."
            );
        }
        let value = metadata.context(UPGRADE)?;
        let invalid = if call.is_some_and(|c| c["type"] == "video_metadata_call") {
            METADATA_ERROR
        } else {
            INVALID
        };
        ensure!(inline_reply(&value, call), invalid);
        Ok(value)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    mime: String,
    data: String,
    call: Option<Value>,
}

pub(super) async fn sample_on_worker(bound: bool, input: Value) -> Result<ToolOutput> {
    ensure!(
        bound,
        "video requires a bound reverse worker for this session"
    );
    ensure!(input.is_object(), "Expected an inline video attachment");
    let input: Input = serde_json::from_value(input)
        .map_err(|_| anyhow::anyhow!("Expected an inline video attachment"))?;
    check_call(input.call.as_ref())?;
    let sample = Local
        .sample(&input.mime, &input.data, input.call.as_ref())
        .await?;
    Ok(ToolOutput::new("").with_metadata(sample))
}

// Only allow native read options, not alternate sources. Local validates
// interval, frame options and the actual attachment before invoking FFmpeg.
fn check_call(call: Option<&Value>) -> Result<()> {
    const OPTIONS: &[&str] = &[
        "type",
        "id",
        "call_id",
        "video_id",
        "execution",
        "file_id",
        "status",
        "start_seconds",
        "end_seconds",
        "modalities",
        "frames",
        "compression",
    ];
    if let Some(call) = call {
        ensure!(
            matches!(
                call["type"].as_str(),
                Some("video_read_call" | "video_metadata_call")
            ) && call["file_id"].is_null()
                && call["video_id"]
                    .as_str()
                    .is_some_and(|id| !id.contains(['/', '\\', ':']))
                && call
                    .as_object()
                    .is_some_and(|fields| fields.keys().all(|k| OPTIONS.contains(&k.as_str()))),
            "Only inline video reads are supported"
        );
    }
    Ok(())
}

// Check the base64 envelope and container signatures only. Never invoke a
// media codec on the gateway, even to validate a worker response.
fn inline_bytes(value: &Value, prefix: &str, remaining: &mut usize) -> Result<Vec<u8>> {
    let url = value.as_str().context(INVALID)?;
    *remaining = remaining.checked_sub(url.len()).context(INVALID)?;
    STANDARD
        .decode(url.strip_prefix(prefix).context(INVALID)?)
        .context(INVALID)
}

// A reverse worker is not trusted to provide URLs for the gateway or the
// upstream API to fetch. Only accept the bounded inline shapes returned by Local.
fn inline_reply(value: &Value, call: Option<&Value>) -> bool {
    let mut remaining = MAX_SAMPLE_BYTES;
    let time = |v: &Value| v.as_f64().is_some_and(|t| t >= 0.0);
    let mut frames = |v: &Value, limit| {
        v.as_array().is_some_and(|items| {
            (1..=limit).contains(&items.len())
                && items.iter().all(|frame| {
                    frame.as_object().is_some_and(|o| o.len() == 2)
                        && time(&frame["timestamp_seconds"])
                        && inline_bytes(
                            &frame["image_url"],
                            "data:image/jpeg;base64,",
                            &mut remaining,
                        )
                        .is_ok_and(|jpeg| {
                            jpeg.starts_with(&[0xff, 0xd8]) && jpeg.ends_with(&[0xff, 0xd9])
                        })
                })
        })
    };
    let Some(call) = call else {
        return frames(value, 12);
    };
    if call["type"] == "video_metadata_call" {
        return valid_metadata(value);
    }
    if let Some(message) = value.as_str() {
        // Recoverable decoder errors are short plain-text native receipts.
        return (1..=256).contains(&message.len())
            && message
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" ,.-".contains(&b));
    }
    let Some(fields) = value.as_object() else {
        return false;
    };
    !fields.is_empty()
        && fields
            .keys()
            .all(|k| matches!(k.as_str(), "frames" | "audio"))
        && fields.get("frames").is_none_or(|v| frames(v, 128))
        && fields.get("audio").is_none_or(|v| {
            v.as_object().is_some_and(|o| o.len() == 2)
                && time(&v["start_seconds"])
                && inline_bytes(&v["audio_url"], "data:audio/wav;base64,", &mut remaining)
                    .is_ok_and(|wav| wav.starts_with(b"RIFF") && wav.get(8..12) == Some(b"WAVE"))
        })
}

#[cfg(test)]
#[path = "video_tests.rs"]
mod tests;
