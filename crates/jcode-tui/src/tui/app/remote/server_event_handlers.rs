use super::*;

pub(super) fn handle_todos(
    app: &mut App,
    remote: &impl RemoteEventState,
    session_id: String,
    payload: String,
    pushes: bool,
) -> bool {
    // A resume pushes the current snapshot before History. Even a byte-identical
    // answer on reconnect satisfies the first poll, but a stale session cannot.
    let expected = app
        .active_client_session_id()
        .or(app.resume_session_id.as_deref());
    if expected != Some(session_id.as_str()) {
        return false;
    }
    app.remote_todos_pushed = pushes;
    if pushes && !remote.has_loaded_history() {
        app.remote_todos_requested_at = Some(Instant::now());
    }
    app.receive_remote_todos(session_id, payload)
}

fn tool_duration_secs(
    name: &str,
    output: &str,
    error: Option<&str>,
    observed: Option<f32>,
) -> Option<f32> {
    DisplayMessage::tool_duration_from_output(output)
        .or_else(|| error.and_then(DisplayMessage::tool_duration_from_output))
        .or_else(|| {
            // A provider may send only the completed search. In that case a
            // sub-millisecond interval measures event dispatch, not the search.
            observed.filter(|&seconds| {
                name != crate::message::provider_native::PROVIDER_NATIVE_WEB_SEARCH_TOOL
                    || seconds >= 0.001
            })
        })
}

pub(super) fn handle_tool_done(
    app: &mut App,
    remote: &mut impl RemoteEventState,
    id: String,
    name: String,
    output: String,
    error: Option<String>,
) -> bool {
    use jcode_tui_tool_display::tool_receipt;

    let duration_secs = tool_duration_secs(
        &name,
        &output,
        error.as_deref(),
        remote.take_tool_duration(&id),
    );
    // The output can include completed batch siblings that the shorter error
    // omits. Use the error only if there's no body after the timing header.
    let failed = error.is_some();
    let output = match error {
        Some(reason) if tool_receipt(&name, &output).is_empty() => reason,
        _ => output,
    };
    let display_output = if failed {
        // A local edit diff is not evidence of what a failed remote tool did.
        remote.discard_tool(&id);
        let receipt = tool_receipt(&name, &output);
        if receipt.is_empty() {
            "Error: No diagnostic captured".to_string()
        } else if let Some(reason) = receipt.strip_prefix("error:") {
            // A lowercase diagnostic alone can be quoted data from a read.
            format!("Error:{reason}")
        } else if ["Error:", "Failed:", "[Error]"]
            .iter()
            .any(|prefix| receipt.starts_with(prefix))
        {
            output.clone()
        } else {
            format!("Error: {output}")
        }
    } else {
        remote.handle_tool_done(&id, &name, &output)
    };
    let existing_tool_call = app
        .streaming_tool_calls
        .iter()
        .find(|tc| tc.id == id)
        .cloned();
    let tool_call = existing_tool_call.unwrap_or_else(|| ToolCall {
        id: id.clone(),
        name: name.clone(),
        input: serde_json::Value::Null,
        intent: None,
        thought_signature: None,
    });
    app.commit_pending_streaming_assistant_message();
    crate::tui::mermaid::clear_streaming_preview_diagram();
    let is_batch = tool_call.name == "batch";
    app.observe_tool_result(&tool_call, &output, failed, None);
    app.note_tool_completed(&tool_call, failed);
    app.note_tool_completed_for_subscribe_nudge(&tool_call, duration_secs, &output, failed);
    app.push_display_message(DisplayMessage {
        role: "tool".to_string(),
        content: display_output,
        tool_calls: vec![],
        duration_secs,
        title: None,
        tool_data: Some(tool_call.clone()),
    });
    app.note_todo_gate_result(&tool_call, &output, failed);
    if is_batch {
        app.batch_progress = None;
    }
    // Only remove the completed call. When the model emits several tool calls
    // in one assistant message, siblings that already streamed their parsed
    // input/intent are still waiting for their own ToolDone; clearing the
    // whole list here made their rows render with no intent or summary.
    app.streaming_tool_calls.retain(|tc| tc.id != id);
    app.stream_message_ended = false;
    app.status = ProcessingStatus::Streaming;
    // The ask_user tool call just completed. It only completes without a
    // client answer on the server-side timeout (auto-picked option 1) or a
    // forced channel close, so the chooser card it raised is dead: nobody
    // will ever consume another answer sent to that request_id. Drop it now
    // instead of leaving a locked input box until the turn ends. The chooser
    // is normally already gone (the answer cleared it); this is the safety
    // net for the paths that resolve server-side.
    if name == "ask_user"
        && let Some(decision) = app.pending_decision.take()
    {
        if decision.request_id != format!("decision-{id}") {
            // A different decision is pending (ask_user nested in batch or a
            // second ask); keep it.
            app.pending_decision = Some(decision);
        } else {
            // The matching chooser was resolved server-side (timeout
            // auto-pick): the turn resumes, so publish `working` over
            // OSC 9 for herdr/herdr-webui.
            crate::tui::app::decision_osc9::emit_decision_osc9(false);
        }
    }
    true
}

pub(super) fn handle_generated_image(
    app: &mut App,
    id: String,
    path: String,
    metadata_path: Option<String>,
    output_format: String,
    revised_prompt: Option<String>,
) -> bool {
    app.pause_streaming_tps(false);
    app.commit_pending_streaming_assistant_message();
    let input = crate::message::generated_image_tool_input(
        &path,
        metadata_path.as_deref(),
        &output_format,
        revised_prompt.as_deref(),
    );
    let tool_call = ToolCall {
        id: id.clone(),
        name: crate::message::GENERATED_IMAGE_TOOL_NAME.to_string(),
        input,
        intent: Some("OpenAI native image generation".to_string()),
        thought_signature: None,
    };
    let summary = crate::message::generated_image_summary(
        &path,
        metadata_path.as_deref(),
        &output_format,
        revised_prompt.as_deref(),
    );
    app.push_display_message(DisplayMessage {
        role: "tool".to_string(),
        content: summary,
        tool_calls: vec![],
        duration_secs: None,
        title: Some("Generated image".to_string()),
        tool_data: Some(tool_call),
    });
    app.status = ProcessingStatus::Streaming;
    true
}

pub(super) fn handle_compact_result(app: &mut App, message: String, success: bool) -> bool {
    app.push_display_message(DisplayMessage::system(message));
    if success {
        app.set_status_notice("Compacting context");
    } else {
        app.set_status_notice("Compaction failed");
    }
    false
}

pub(super) fn handle_resume_all_result(app: &mut App, resumed: usize, message: String) -> bool {
    app.push_display_message(DisplayMessage::system(message));
    if resumed == 0 {
        app.set_status_notice("No sessions to resume");
    } else if resumed == 1 {
        app.set_status_notice("Resuming 1 session");
    } else {
        app.set_status_notice(format!("Resuming {} sessions", resumed));
    }
    false
}

#[test]
fn native_search_duration_ignores_only_unmeasurable_client_timing() {
    let dispatch = Some(0.000016);
    assert_eq!(
        tool_duration_secs("web_search", "done", None, dispatch),
        None
    );
    assert_eq!(
        tool_duration_secs("websearch", "done", None, dispatch),
        dispatch
    );
    assert_eq!(
        tool_duration_secs("web_search", "done", None, Some(0.001)),
        Some(0.001)
    );
    assert_eq!(
        tool_duration_secs(
            "web_search",
            "[tool timing: duration=0ms] done",
            None,
            dispatch
        ),
        Some(0.0)
    );
}
