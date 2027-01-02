use super::*;

// The admin view is best-effort, but a malformed saved snapshot should be
// diagnosable without logging any conversation or account data.
fn decoded<T>(value: serde_json::Result<T>) -> Option<T> {
    match value {
        Ok(value) => Some(value),
        Err(_) => {
            oplog::log("gateway could not convert an admin transcript snapshot");
            None
        }
    }
}

/// Saved transcripts are only written when a turn completes. Merge the turn
/// checkpoint so sessions whose first (or latest) turn is still running, or
/// died mid-turn, still show their conversation including the pending prompt.
pub(super) fn admin_transcript_view(
    (tenant, session): (&str, &str),
    transcript: Option<Vec<u8>>,
    checkpoint: Option<Vec<u8>>,
    progress: Option<LiveTurnProgress>,
    view: Option<client_view::ClientView>,
) -> Option<Vec<u8>> {
    let checkpoint: Option<serde_json::Value> =
        checkpoint.and_then(|b| decoded(serde_json::from_slice(&b)));
    let unfinished = checkpoint
        .as_ref()
        .and_then(|c| c.get("unfinished").or_else(|| c.get("in_flight")))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let pending = checkpoint
        .as_ref()
        .filter(|_| unfinished || transcript.is_none());
    let mut saved: serde_json::Value = match &transcript {
        Some(bytes) => decoded(serde_json::from_slice(bytes))?,
        None => serde_json::json!({ "turns": [] }),
    };
    if let Some(obj) = saved.as_object_mut() {
        session_file::remove_receipts(obj);
        // A user-supplied session file cannot stand in for a client report.
        obj.remove("client_view");
        if let Some(view) = &view {
            obj.insert("client_view".into(), decoded(serde_json::to_value(view))?);
        }
        let awaiting_admission =
            pending.is_some_and(|cp| admin_awaiting_admission(tenant, session, cp));
        // Saved transcripts can be uploaded by clients. Never trust queue fields there.
        obj.remove("pending_dispatch");
        obj.remove("pending_turn_id");
        obj.insert("awaiting_admission".into(), awaiting_admission.into());
    }
    let encode = |mut view| {
        session_index::redact_replay(&mut view);
        decoded(serde_json::to_vec(&view))
    };
    let Some(cp) = pending else {
        return (transcript.is_some() || view.is_some())
            .then(|| encode(saved))
            .flatten();
    };
    let prompt = cp["prompt"].as_str().unwrap_or("");
    let mut history = cp["context"]["history"]
        .as_array()
        .cloned()
        .or_else(|| {
            saved["context"]["history"]
                .as_array()
                .filter(|h| !h.is_empty())
                .cloned()
        })
        .or_else(|| saved["relay_history"].as_array().cloned())
        .unwrap_or_else(Vec::new);
    match &cp["context"]["current_message"] {
        serde_json::Value::Null if !prompt.is_empty() => history.push(serde_json::json!({
            "role": "user",
            "content": [{"type": "text", "text": prompt}],
        })),
        serde_json::Value::Null => {}
        message => history.push(message.clone()),
    }
    if history.is_empty() {
        return (transcript.is_some() || view.is_some())
            .then(|| encode(saved))
            .flatten();
    }
    // The viewer prefers `context.history`; drop the stale one so the merged
    // relay history (which includes the pending turn) is shown.
    if let Some(obj) = saved.as_object_mut() {
        obj.remove("context");
        obj.insert("relay_history".into(), serde_json::Value::Array(history));
        obj.insert("in_flight".into(), unfinished.into());
        // Only this generation's registry can supply live progress.
        obj.insert("live_progress".into(), serde_json::json!(progress));
        obj.insert("turn_started_at".into(), cp["updated_at_unix_s"].clone());
    }
    encode(saved)
}
