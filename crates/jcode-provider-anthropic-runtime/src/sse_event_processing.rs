use super::*;

/// Process an SSE event and return StreamEvents if applicable
pub(super) fn process_sse_event(
    event: &SseEvent,
    state: &mut SseStreamState,
    is_oauth: bool,
) -> Vec<StreamEvent> {
    let mut events = Vec::new();

    match event.event_type.as_str() {
        "message_start" => {
            // Extract usage from message_start (includes cache info)
            if let Ok(parsed) = serde_json::from_str::<MessageStartEvent>(&event.data) {
                // The server echoes the model that actually served the request.
                // Log it so we can confirm there was no silent server-side
                // substitution (and surface it under JCODE_LOG_SERVED_MODEL).
                if let Some(served) = parsed
                    .message
                    .model
                    .as_deref()
                    .filter(|model| !model.trim().is_empty())
                {
                    if state.served_model.as_deref() != Some(served) {
                        events.push(StreamEvent::ResolvedModel {
                            model: served.to_string(),
                        });
                    }
                    state.served_model = Some(served.to_string());
                    jcode_base::logging::info(&format!("Anthropic served model={}", served));
                    if jcode_env::var("JCODE_LOG_SERVED_MODEL").is_ok() {
                        eprintln!("[anthropic] served model={served}");
                    }
                    // Anthropic can silently alias an unavailable/retired model
                    // id to a different model (observed: claude-fable-5 ->
                    // claude-haiku-4-5). That is a correctness hazard: the user
                    // believes they are on the requested flagship. Warn loudly
                    // once per stream when the served base id differs.
                    let served_base = strip_1m_suffix(served).to_ascii_lowercase();
                    if !state.requested_model_base.is_empty()
                        && !state.warned_model_substitution
                        && served_base != state.requested_model_base
                    {
                        state.warned_model_substitution = true;
                        jcode_base::logging::warn(&format!(
                            "Anthropic served a DIFFERENT model than requested: requested '{}', served '{}'. The requested model is likely unavailable and is being substituted server-side.",
                            state.requested_model_base, served_base
                        ));
                        events.push(StreamEvent::StatusDetail {
                            detail: format!(
                                "⚠ Anthropic served '{}' instead of requested '{}' (requested model unavailable)",
                                served_base, state.requested_model_base
                            ),
                        });
                    }
                }
                if let Some(usage) = parsed.message.usage {
                    usage_recording::update_usage(state, usage);
                }
            }
        }
        "content_block_start" => {
            if let Ok(parsed) = serde_json::from_str::<ContentBlockStartEvent>(&event.data) {
                match parsed.content_block {
                    ApiContentBlockStart::Text { .. } => {
                        // Text block starting - nothing to emit yet
                    }
                    ApiContentBlockStart::Thinking { _thinking, .. } => {
                        state.current_thinking_block = true;
                        events.push(StreamEvent::ThinkingStart);
                        if !_thinking.is_empty() {
                            events.push(StreamEvent::ThinkingDelta(_thinking));
                        }
                    }
                    ApiContentBlockStart::RedactedThinking { .. } => {
                        state.current_thinking_block = true;
                        events.push(StreamEvent::ThinkingStart);
                    }
                    ApiContentBlockStart::ToolUse { id, name } => {
                        let mapped_name = if is_oauth {
                            map_tool_name_from_oauth(&name)
                        } else {
                            name.clone()
                        };
                        // Start accumulating tool use
                        state.current_tool_use = Some(ToolUseAccumulator {
                            input_json: String::new(),
                        });
                        events.push(StreamEvent::ToolUseStart {
                            id,
                            name: mapped_name,
                        });
                    }
                    ApiContentBlockStart::Unknown => {
                        // Server tool blocks are kept verbatim for replay; any
                        // other newer block type is ignored. Parsing succeeded
                        // either way, so the rest of the stream stays intact.
                        match native_web_search::server_block_start(&event.data) {
                            native_web_search::ServerBlockStart::Streaming(acc) => {
                                state.current_server_block = Some(acc);
                            }
                            native_web_search::ServerBlockStart::Complete(item) => {
                                events.push(StreamEvent::ProviderNative {
                                    provider: jcode_message_types::provider_native::PROVIDER_NATIVE_ANTHROPIC
                                        .to_string(),
                                    item,
                                });
                            }
                            native_web_search::ServerBlockStart::Other => {
                                jcode_base::logging::warn(
                                    "Anthropic stream sent an unrecognized content_block_start type; ignoring the block",
                                );
                            }
                        }
                    }
                }
            }
        }
        "content_block_delta" => {
            if let Ok(parsed) = serde_json::from_str::<ContentBlockDeltaEvent>(&event.data) {
                match parsed.delta {
                    ApiDelta::Text { text } => {
                        events.push(StreamEvent::TextDelta(text));
                    }
                    ApiDelta::InputJson { partial_json } => {
                        if let Some(block) = state.current_server_block.as_mut() {
                            block.push_input(&partial_json);
                            return events;
                        }
                        if let Some(tool) = state.current_tool_use.as_mut() {
                            tool.input_json.push_str(&partial_json);
                        }
                        events.push(StreamEvent::ToolInputDelta(partial_json));
                    }
                    ApiDelta::Thinking { thinking } => {
                        events.push(StreamEvent::ThinkingDelta(thinking));
                    }
                    ApiDelta::Signature { signature } => {
                        events.push(StreamEvent::ThinkingSignatureDelta(signature));
                    }
                }
            }
        }
        "content_block_stop" => {
            if let Some(block) = state.current_server_block.take() {
                events.push(StreamEvent::ProviderNative {
                    provider: jcode_message_types::provider_native::PROVIDER_NATIVE_ANTHROPIC
                        .to_string(),
                    item: block.finish(),
                });
                return events;
            }
            // If we were accumulating a tool_use, it's complete now
            if state.current_tool_use.take().is_some() {
                events.push(StreamEvent::ToolUseEnd);
            } else if state.current_thinking_block {
                state.current_thinking_block = false;
                events.push(StreamEvent::ThinkingEnd);
            }
        }
        "message_delta" => {
            if let Ok(parsed) = serde_json::from_str::<MessageDeltaEvent>(&event.data) {
                if let Some(usage) = parsed.usage {
                    usage_recording::update_usage(state, usage);
                }
                if let Some(stop_reason) = parsed.delta.stop_reason {
                    events.push(StreamEvent::MessageEnd {
                        stop_reason: Some(stop_reason),
                    });
                }
            }
        }
        "message_stop" => {
            // Final message stop - we may have already sent MessageEnd via message_delta
        }
        "ping" => {
            // Keepalive. Surface it as a phase event instead of swallowing it:
            // during silent reasoning phases (adaptive thinking with hidden or
            // summarized display) pings can be the only upstream traffic, and
            // downstream consumers (the TUI stall guard) need to see *some*
            // event to know the stream is alive (issue #451).
            events.push(StreamEvent::ConnectionPhase {
                phase: jcode_message_types::ConnectionPhase::Streaming,
            });
        }
        "error" => {
            jcode_base::logging::error("Anthropic stream error (upstream body omitted)");
            events.push(StreamEvent::Error {
                message: jcode_provider_core::recovery::error_body_stop(&event.data)
                    .map(|stop| stop.marker().to_owned())
                    .unwrap_or_else(|| event.data.clone()),
                retry_after_secs: None,
            });
        }
        _ => {
            // Unknown event type, ignore
        }
    }

    events
}
