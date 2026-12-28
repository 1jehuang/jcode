//! Preserve managed history and distinguish incompatible uploads at admission.
use super::*;

fn read_history(ctx: &TenantContext, session_id: &str) -> Result<Option<Vec<u8>>> {
    ctx.store()
        .read_optional(format!("sessions/{session_id}.json"))
        .context("read stored transcript")
}

fn decode_history(bytes: Option<&[u8]>) -> serde_json::Result<StoredTranscript> {
    let Some(bytes) = bytes else {
        return Ok(StoredTranscript::default());
    };
    let mut transcript: StoredTranscript = serde_json::from_slice(bytes)?;
    // The legacy session API also accepts arbitrary arrays. Only a
    // named, gateway-reserved field can ever carry a response receipt.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        transcript.last_response_usage = None;
        transcript.last_execution_environments = None;
        transcript.last_session_api_cost = None;
        transcript.native_commits.clear();
    }
    Ok(transcript)
}

pub(in crate::gateway) fn load_transcript(
    ctx: &TenantContext,
    session_id: &str,
) -> Result<StoredTranscript> {
    decode_history(read_history(ctx, session_id)?.as_deref()).context("decode stored transcript")
}

pub(super) const UPLOAD_CONFLICT: &str =
    "This session contains an uploaded file, not hosted chat history. Start a new session.";

/// Under the turn lease, distinguish a conflicting legacy upload from damage
/// to a hosted conversation. Never treat an unreadable file as empty history.
pub(super) fn load_submission_history(
    ctx: &TenantContext,
    session_id: &str,
) -> std::result::Result<StoredTranscript, (&'static str, anyhow::Error)> {
    let internal = |error| ("500 Internal Server Error", error);
    let bytes = read_history(ctx, session_id).map_err(internal)?;
    match decode_history(bytes.as_deref()) {
        Err(error)
            if error.is_data()
                && bytes.as_deref().is_some_and(|bytes| {
                    session_file::is_unmanaged_document(ctx, session_id, bytes)
                }) =>
        {
            Err(("409 Conflict", anyhow::anyhow!(UPLOAD_CONFLICT)))
        }
        result => result.context("decode stored transcript").map_err(internal),
    }
}
