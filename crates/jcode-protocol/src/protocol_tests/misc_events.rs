#[test]
fn test_transcript_request_roundtrip() -> Result<()> {
    let req = Request::Transcript {
        id: 77,
        text: "hello from whisper".to_string(),
        mode: TranscriptMode::Send,
        session_id: Some("sess_abc".to_string()),
    };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"transcript\""));
    let decoded = parse_request_json(&json)?;
    assert_eq!(decoded.id(), 77);
    let Request::Transcript {
        text,
        mode,
        session_id,
        ..
    } = decoded
    else {
        return Err(anyhow!("expected Transcript request"));
    };
    assert_eq!(text, "hello from whisper");
    assert_eq!(mode, TranscriptMode::Send);
    assert_eq!(session_id.as_deref(), Some("sess_abc"));
    Ok(())
}

#[test]
fn test_transcript_event_roundtrip() -> Result<()> {
    let event = ServerEvent::Transcript {
        text: "dictated text".to_string(),
        mode: TranscriptMode::Replace,
    };
    let json = encode_event(&event);
    assert!(json.contains("\"type\":\"transcript\""));
    let decoded = parse_event_json(json.trim())?;
    let ServerEvent::Transcript { text, mode } = decoded else {
        return Err(anyhow!("expected Transcript event"));
    };
    assert_eq!(text, "dictated text");
    assert_eq!(mode, TranscriptMode::Replace);
    Ok(())
}

#[test]
fn test_memory_activity_event_roundtrip() -> Result<()> {
    let event = ServerEvent::MemoryActivity {
        activity: MemoryActivitySnapshot {
            state: MemoryStateSnapshot::SidecarChecking { count: 3 },
            state_age_ms: 275,
            pipeline: Some(MemoryPipelineSnapshot {
                search: MemoryStepStatusSnapshot::Done,
                search_result: Some(MemoryStepResultSnapshot {
                    summary: "5 hits".to_string(),
                    latency_ms: 14,
                }),
                verify: MemoryStepStatusSnapshot::Running,
                verify_result: None,
                verify_progress: Some((1, 3)),
                inject: MemoryStepStatusSnapshot::Pending,
                inject_result: None,
                maintain: MemoryStepStatusSnapshot::Pending,
                maintain_result: None,
            }),
        },
    };

    let json = encode_event(&event);
    assert!(json.contains("\"type\":\"memory_activity\""));
    let decoded = parse_event_json(json.trim())?;
    let ServerEvent::MemoryActivity { activity } = decoded else {
        return Err(anyhow!("expected MemoryActivity event"));
    };
    assert_eq!(
        activity.state,
        MemoryStateSnapshot::SidecarChecking { count: 3 }
    );
    assert_eq!(activity.state_age_ms, 275);
    let pipeline = activity
        .pipeline
        .ok_or_else(|| anyhow!("pipeline snapshot"))?;
    assert_eq!(pipeline.search, MemoryStepStatusSnapshot::Done);
    assert_eq!(pipeline.verify, MemoryStepStatusSnapshot::Running);
    assert_eq!(pipeline.verify_progress, Some((1, 3)));
    Ok(())
}

#[test]
fn test_input_shell_request_roundtrip() -> Result<()> {
    let req = Request::InputShell {
        id: 88,
        command: "ls -la".to_string(),
    };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"input_shell\""));
    let decoded = parse_request_json(&json)?;
    assert_eq!(decoded.id(), 88);
    let Request::InputShell { id, command } = decoded else {
        return Err(anyhow!("expected InputShell request"));
    };
    assert_eq!(id, 88);
    assert_eq!(command, "ls -la");
    Ok(())
}

#[test]
fn test_input_shell_result_event_roundtrip() -> Result<()> {
    let event = ServerEvent::InputShellResult {
        result: jcode_message_types::InputShellResult {
            command: "pwd".to_string(),
            cwd: Some("/tmp/project".to_string()),
            output: "/tmp/project\n".to_string(),
            exit_code: Some(0),
            duration_ms: 7,
            truncated: false,
            failed_to_start: false,
        },
    };
    let json = encode_event(&event);
    assert!(json.contains("\"type\":\"input_shell_result\""));
    let decoded = parse_event_json(json.trim())?;
    let ServerEvent::InputShellResult { result } = decoded else {
        return Err(anyhow!("expected InputShellResult event"));
    };
    assert_eq!(result.command, "pwd");
    assert_eq!(result.cwd.as_deref(), Some("/tmp/project"));
    assert_eq!(result.exit_code, Some(0));
    Ok(())
}

#[test]
fn test_protocol_enum_roundtrips_cover_wire_names() -> Result<()> {
    let transcript_modes = [
        (TranscriptMode::Insert, "insert"),
        (TranscriptMode::Append, "append"),
        (TranscriptMode::Replace, "replace"),
        (TranscriptMode::Send, "send"),
    ];
    for (mode, wire) in transcript_modes {
        let json = serde_json::to_string(&mode)?;
        assert_eq!(json, format!("\"{}\"", wire));
        let decoded: TranscriptMode = serde_json::from_str(&json)?;
        assert_eq!(decoded, mode);
    }

    let delivery_modes = [
        (CommDeliveryMode::Notify, "notify"),
        (CommDeliveryMode::Interrupt, "interrupt"),
        (CommDeliveryMode::Wake, "wake"),
    ];
    for (mode, wire) in delivery_modes {
        let json = serde_json::to_string(&mode)?;
        assert_eq!(json, format!("\"{}\"", wire));
        let decoded: CommDeliveryMode = serde_json::from_str(&json)?;
        assert_eq!(decoded, mode);
    }

    let feature_toggles = [
        (FeatureToggle::Memory, "memory"),
        (FeatureToggle::Swarm, "swarm"),
        (FeatureToggle::Autoreview, "autoreview"),
        (FeatureToggle::Autojudge, "autojudge"),
    ];
    for (feature, wire) in feature_toggles {
        let json = serde_json::to_string(&feature)?;
        assert_eq!(json, format!("\"{}\"", wire));
        let decoded: FeatureToggle = serde_json::from_str(&json)?;
        assert_eq!(decoded, feature);
    }

    Ok(())
}

#[test]
fn test_set_feature_roundtrip() -> Result<()> {
    let req = Request::SetFeature {
        id: 77,
        feature: FeatureToggle::Swarm,
        enabled: true,
    };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"set_feature\""));
    let decoded = parse_request_json(&json)?;
    let Request::SetFeature {
        id,
        feature,
        enabled,
    } = decoded
    else {
        return Err(anyhow!("expected SetFeature"));
    };
    assert_eq!(id, 77);
    assert_eq!(feature, FeatureToggle::Swarm);
    assert!(enabled);
    Ok(())
}

#[test]
fn test_set_route_deserializes_as_set_model_compat_alias() -> Result<()> {
    // Legacy/desktop compatibility shape: a bare model string under the
    // `set_route` tag. `decode_request` (not raw serde) normalizes it.
    let decoded = decode_request(r#"{"type":"set_route","id":42,"model":"claude-opus-4-5"}"#)?;
    let Request::SetModel { id, model } = decoded else {
        return Err(anyhow!(
            "expected set_route compatibility alias to decode as SetModel"
        ));
    };
    assert_eq!(id, 42);
    assert_eq!(model, "claude-opus-4-5");
    Ok(())
}

#[test]
fn test_structured_set_route_decodes_as_set_route_not_set_model() -> Result<()> {
    // Regression for the "Invalid request: missing field `model`" bug seen when
    // switching models via the picker: a structured `set_route` request (with a
    // `selection` object, no `model` field) must decode as `Request::SetRoute`,
    // not be shadowed by the legacy `set_model` compatibility path.
    let request = Request::SetRoute {
        automatic_failover: false,
        retry_failed_input: false,
        verification: None,
        id: 7,
        selection: jcode_provider_core::RouteSelection {
            model: "gpt-5.5".to_string(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIApiKey,
            api_method: "openai-api".to_string(),
            provider_label: "OpenAI".to_string(),
            detail: String::new(),
        },
    };
    let line = serde_json::to_string(&request)?;
    assert!(line.contains("\"type\":\"set_route\""));

    let decoded = decode_request(&line)?;
    let Request::SetRoute {
        id,
        selection,
        automatic_failover,
        retry_failed_input,
        ..
    } = decoded
    else {
        return Err(anyhow!(
            "expected structured set_route to decode as SetRoute, got {decoded:?}"
        ));
    };
    assert!(!automatic_failover);
    assert!(!retry_failed_input);
    assert_eq!(id, 7);
    assert_eq!(selection.model, "gpt-5.5");
    Ok(())
}

#[test]
fn test_jcode_subscription_set_route_is_wire_safe() -> Result<()> {
    let request = Request::SetRoute {
        automatic_failover: false,
        retry_failed_input: false,
        verification: None,
        id: 8,
        selection: jcode_provider_core::RouteSelection {
            model: "gpt-5.5".to_string(),
            runtime_key: jcode_provider_core::RuntimeKey::JcodeSubscription,
            api_method: "jcode-subscription".to_string(),
            provider_label: "Jcode Subscription".to_string(),
            detail: "jcode subscription routing · managed server-side".to_string(),
        },
    };

    let line = serde_json::to_string(&request)?;
    assert!(line.contains("\"type\":\"set_route\""));
    assert!(line.contains("\"kind\":\"jcode-subscription\""));

    let decoded = decode_request(&line)?;
    let Request::SetRoute {
        id,
        selection,
        automatic_failover,
        ..
    } = decoded
    else {
        return Err(anyhow!("expected Jcode SetRoute, got {decoded:?}"));
    };
    assert!(!automatic_failover);
    assert_eq!(id, 8);
    assert_eq!(selection.model, "gpt-5.5");
    assert_eq!(
        selection.runtime_key,
        jcode_provider_core::RuntimeKey::JcodeSubscription
    );
    assert_eq!(selection.routed_model_spec(), "gpt-5.5");
    Ok(())
}

#[test]
fn test_set_route_retry_markers_and_legacy_defaults() -> Result<()> {
    let selection = jcode_provider_core::RouteSelection {
        model: "gpt-6.1-sol".to_string(),
        runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
        api_method: "openai-oauth@work".to_string(),
        provider_label: "OpenAI".to_string(),
        detail: String::new(),
    };
    let request = Request::SetRoute {
        id: 19,
        selection,
        automatic_failover: true,
        retry_failed_input: false,
        verification: None,
    };
    let mut wire = serde_json::to_value(&request)?;
    assert_eq!(wire["automatic_failover"], true);
    assert!(wire.get("retry_failed_input").is_none());
    let Request::SetRoute {
        automatic_failover,
        selection,
        ..
    } = decode_request(&wire.to_string())?
    else {
        panic!("expected SetRoute");
    };
    assert!(automatic_failover);
    assert_eq!(selection.account_label(), Some("work"));
    wire.as_object_mut().unwrap().remove("automatic_failover");
    assert!(matches!(
        decode_request(&wire.to_string())?,
        Request::SetRoute {
            automatic_failover: false,
            retry_failed_input: false,
            ..
        }
    ));
    wire["retry_failed_input"] = true.into();
    assert!(matches!(
        decode_request(&wire.to_string())?,
        Request::SetRoute {
            automatic_failover: false,
            retry_failed_input: true,
            ..
        }
    ));
    Ok(())
}

#[test]
fn test_grok_build_set_route_is_wire_safe() -> Result<()> {
    let request = Request::SetRoute {
        automatic_failover: false,
        retry_failed_input: false,
        verification: None,
        id: 9,
        selection: jcode_provider_core::RouteSelection {
            model: "grok-build:grok-4.6".to_string(),
            runtime_key: jcode_provider_core::RuntimeKey::GrokBuild,
            api_method: "grok-build-acp".to_string(),
            provider_label: "Grok Build".to_string(),
            detail: "Grok Build subscription via Jcode-managed ACP".to_string(),
        },
    };

    let line = serde_json::to_string(&request)?;
    assert!(line.contains("\"type\":\"set_route\""));
    assert!(line.contains("\"kind\":\"grok-build\""));

    let decoded = decode_request(&line)?;
    let Request::SetRoute {
        id,
        selection,
        automatic_failover,
        ..
    } = decoded
    else {
        return Err(anyhow!("expected Grok Build SetRoute, got {decoded:?}"));
    };
    assert!(!automatic_failover);
    assert_eq!(id, 9);
    assert_eq!(selection.model, "grok-build:grok-4.6");
    assert_eq!(
        selection.runtime_key,
        jcode_provider_core::RuntimeKey::GrokBuild
    );
    assert_eq!(selection.routed_model_spec(), "grok-build:grok-4.6");
    Ok(())
}

#[test]
fn test_unknown_runtime_key_other_set_route_is_wire_safe() -> Result<()> {
    let request = Request::SetRoute {
        automatic_failover: false,
        retry_failed_input: false,
        verification: None,
        id: 10,
        selection: jcode_provider_core::RouteSelection {
            model: "custom-model".to_string(),
            runtime_key: jcode_provider_core::RuntimeKey::Other {
                method: "custom-acp".to_string(),
            },
            api_method: "custom-acp".to_string(),
            provider_label: "Custom".to_string(),
            detail: String::new(),
        },
    };

    let line = serde_json::to_string(&request)
        .map_err(|error| anyhow!("Other runtime key must serialize: {error}"))?;
    assert!(line.contains("\"type\":\"set_route\""));
    assert!(line.contains("\"kind\":\"other\""));
    assert!(line.contains("\"method\":\"custom-acp\""));

    let decoded = decode_request(&line)?;
    let Request::SetRoute { selection, .. } = decoded else {
        return Err(anyhow!("expected Other SetRoute, got {decoded:?}"));
    };
    assert_eq!(
        selection.runtime_key,
        jcode_provider_core::RuntimeKey::Other {
            method: "custom-acp".to_string()
        }
    );
    Ok(())
}

#[test]
fn test_subscribe_request_roundtrip_preserves_session_takeover_flags() -> Result<()> {
    let req = Request::Subscribe {
        system_prompt: None,
        tool_allowlist: None,
        supports_pdf_panels: true,
        supports_user_response: true,
        supports_server_failover: false,
        supports_turn_identity: false,
        id: 89,
        working_dir: Some("/tmp/project".to_string()),
        selfdev: Some(true),
        target_session_id: Some("sess_target".to_string()),
        require_live: true,
        relay_handoff: None,
        client_instance_id: Some("client-123".to_string()),
        client_has_local_history: true,
        history_base: None,
        allow_session_takeover: true,
        crash_on_disconnect: true,
        continue_on_disconnect: true,
        terminal_env: vec![("ZELLIJ_SESSION_NAME".to_string(), "sessionB".to_string())],
        client_name: None,
    };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"subscribe\""));
    assert!(json.contains("\"require_live\":true"));
    let decoded = parse_request_json(&json)?;
    let Request::Subscribe {
        system_prompt: _,
        tool_allowlist: _,
        supports_pdf_panels,
        supports_user_response,
        supports_server_failover: _,
        supports_turn_identity: _,
        id,
        working_dir,
        selfdev,
        target_session_id,
        require_live,
        relay_handoff: None,
        client_instance_id,
        client_has_local_history,
        history_base: _,
        allow_session_takeover,
        crash_on_disconnect,
        continue_on_disconnect,
        terminal_env,
        client_name: _,
    } = decoded
    else {
        return Err(anyhow!("expected Subscribe"));
    };
    assert_eq!(id, 89);
    assert!(supports_pdf_panels);
    assert!(supports_user_response);
    assert_eq!(working_dir.as_deref(), Some("/tmp/project"));
    assert_eq!(selfdev, Some(true));
    assert_eq!(target_session_id.as_deref(), Some("sess_target"));
    assert!(require_live);
    assert_eq!(client_instance_id.as_deref(), Some("client-123"));
    assert!(client_has_local_history);
    assert!(allow_session_takeover);
    assert!(crash_on_disconnect);
    assert!(continue_on_disconnect);
    assert_eq!(
        terminal_env,
        vec![("ZELLIJ_SESSION_NAME".to_string(), "sessionB".to_string())]
    );
    Ok(())
}

#[test]
fn test_subscribe_request_defaults_optional_flags() -> Result<()> {
    let json = r#"{"type":"subscribe","id":91}"#;
    let decoded = parse_request_json(json)?;
    assert!(!serde_json::to_string(&decoded)?.contains("require_live"));
    assert!(!serde_json::to_string(&decoded)?.contains("relay_handoff"));
    let Request::Subscribe {
        system_prompt: _,
        tool_allowlist: _,
        supports_pdf_panels,
        supports_user_response,
        supports_server_failover: _,
        supports_turn_identity: _,
        id,
        working_dir,
        selfdev,
        target_session_id,
        require_live,
        relay_handoff: None,
        client_instance_id,
        client_has_local_history,
        history_base: _,
        allow_session_takeover,
        crash_on_disconnect,
        continue_on_disconnect,
        terminal_env,
        client_name: _,
    } = decoded
    else {
        return Err(anyhow!("expected Subscribe"));
    };
    assert_eq!(id, 91);
    assert!(!supports_pdf_panels);
    assert!(!supports_user_response);
    assert_eq!(working_dir, None);
    assert_eq!(selfdev, None);
    assert_eq!(target_session_id, None);
    assert!(!require_live);
    assert_eq!(client_instance_id, None);
    assert!(!client_has_local_history);
    assert!(!allow_session_takeover);
    assert!(!crash_on_disconnect);
    assert!(!continue_on_disconnect);
    assert!(terminal_env.is_empty());
    Ok(())
}

#[test]
fn test_resume_session_defaults_sync_flags() -> Result<()> {
    let json = r#"{"type":"resume_session","id":92,"session_id":"sess_resume"}"#;
    let decoded = parse_request_json(json)?;
    let Request::ResumeSession {
        id,
        session_id,
        client_instance_id,
        client_has_local_history,
        allow_session_takeover,
        client_name: _,
    } = decoded
    else {
        return Err(anyhow!("expected ResumeSession"));
    };
    assert_eq!(id, 92);
    assert_eq!(session_id, "sess_resume");
    assert_eq!(client_instance_id, None);
    assert!(!client_has_local_history);
    assert!(!allow_session_takeover);
    Ok(())
}

#[test]
fn test_resume_all_sessions_request_roundtrip() -> Result<()> {
    let req = Request::ResumeAllSessions { id: 451 };
    let json = serde_json::to_string(&req)?;
    assert!(json.contains("\"type\":\"resume_all_sessions\""));
    let decoded = parse_request_json(&json)?;
    let Request::ResumeAllSessions { id } = decoded else {
        return Err(anyhow!("expected ResumeAllSessions"));
    };
    assert_eq!(id, 451);
    Ok(())
}

#[test]
fn test_resume_all_result_event_roundtrip() -> Result<()> {
    let event = ServerEvent::ResumeAllResult {
        id: 451,
        resumed: 2,
        skipped: 1,
        resumed_sessions: vec!["fox".to_string(), "owl".to_string()],
        message: "Resuming 2 interrupted sessions: fox, owl.".to_string(),
    };
    let json = serde_json::to_string(&event)?;
    assert!(json.contains("\"type\":\"resume_all_result\""));
    let decoded = parse_event_json(&json)?;
    let ServerEvent::ResumeAllResult {
        id,
        resumed,
        skipped,
        resumed_sessions,
        message,
    } = decoded
    else {
        return Err(anyhow!("expected ResumeAllResult"));
    };
    assert_eq!(id, 451);
    assert_eq!(resumed, 2);
    assert_eq!(skipped, 1);
    assert_eq!(resumed_sessions, vec!["fox".to_string(), "owl".to_string()]);
    assert_eq!(message, "Resuming 2 interrupted sessions: fox, owl.");
    Ok(())
}

#[test]
fn test_message_request_roundtrip_preserves_images_video_and_system_reminder() -> Result<()> {
    let req = Request::Message {
        id: 88,
        jarvis_voice: false,
        content: "inspect this".to_string(),
        images: vec![
            ("image/png".to_string(), "AAA".to_string()),
            ("image/jpeg".to_string(), "BBB".to_string()),
            ("video/webm".to_string(), "GkXfow==".to_string()),
        ],
        system_reminder: Some("be concise".to_string()),
        active_skill: Some("verification".to_string()),
        no_reply: true,
        reconcile_turn: None,
    };
    let json = serde_json::to_string(&req)?;
    let decoded = parse_request_json(&json)?;
    let Request::Message {
        id,
        jarvis_voice: false,
        content,
        images,
        system_reminder,
        active_skill,
        no_reply,
        ..
    } = decoded
    else {
        return Err(anyhow!("expected Message"));
    };
    assert_eq!(id, 88);
    assert_eq!(content, "inspect this");
    assert_eq!(images.len(), 3);
    assert_eq!(images[0].0, "image/png");
    assert_eq!(images[1].0, "image/jpeg");
    assert_eq!(images[2], ("video/webm".into(), "GkXfow==".into()));
    assert_eq!(system_reminder.as_deref(), Some("be concise"));
    assert_eq!(active_skill.as_deref(), Some("verification"));
    assert!(no_reply);
    Ok(())
}

#[test]
fn test_provider_guardrail_event_roundtrip() -> Result<()> {
    let event = ServerEvent::ProviderGuardrail {
        stop_reason: Some("refusal".to_string()),
        message: "Provider guardrail stopped the response".to_string(),
    };
    let json = encode_event(&event);
    assert!(json.contains("\"type\":\"provider_guardrail\""));
    let decoded = parse_event_json(json.trim())?;
    let ServerEvent::ProviderGuardrail {
        stop_reason,
        message,
    } = decoded
    else {
        return Err(anyhow!("expected ProviderGuardrail event"));
    };
    assert_eq!(stop_reason.as_deref(), Some("refusal"));
    assert_eq!(message, "Provider guardrail stopped the response");

    // stop_reason is optional on the wire.
    let decoded = parse_event_json(r#"{"type":"provider_guardrail","message":"blocked"}"#)?;
    let ServerEvent::ProviderGuardrail { stop_reason, .. } = decoded else {
        return Err(anyhow!("expected ProviderGuardrail event"));
    };
    assert!(stop_reason.is_none());
    Ok(())
}

#[test]
fn test_message_end_carries_provider_stop_reason() -> Result<()> {
    // `max_tokens` is the only signal that the output budget truncated a turn.
    // Dropping it made a truncated benchmark run look like a clean one, so the
    // reason must survive the wire round trip.
    let event = ServerEvent::MessageEnd {
        stop_reason: Some("max_tokens".to_string()),
    };
    let json = encode_event(&event);
    assert!(json.contains("\"type\":\"message_end\""));
    assert!(json.contains("\"stop_reason\":\"max_tokens\""));

    let decoded = parse_event_json(json.trim())?;
    let ServerEvent::MessageEnd { stop_reason } = decoded else {
        return Err(anyhow!("expected MessageEnd event"));
    };
    assert_eq!(stop_reason.as_deref(), Some("max_tokens"));

    // Older producers omit the field entirely, which must still decode.
    let decoded = parse_event_json(r#"{"type":"message_end"}"#)?;
    let ServerEvent::MessageEnd { stop_reason } = decoded else {
        return Err(anyhow!("expected MessageEnd event"));
    };
    assert!(stop_reason.is_none());

    // A reasonless end-of-turn must not add noise to the wire.
    let json = encode_event(&ServerEvent::MessageEnd { stop_reason: None });
    assert!(!json.contains("stop_reason"), "unexpected field: {json}");
    Ok(())
}

#[test]
fn test_native_ssh_pong_capability_is_backward_compatible() -> Result<()> {
    let legacy: ServerEvent = serde_json::from_str(r#"{"type":"pong","id":7}"#)?;
    assert!(matches!(
        legacy,
        ServerEvent::Pong {
            id: 7,
            native_ssh_protocol: None,
            ..
        }
    ));
    let modern = ServerEvent::Pong {
        id: 7,
        native_ssh_protocol: Some(1),
        capabilities: vec!["session_tools".into()],
        user_connected_session_ids: None,
        user_connected_session_dirs: None,
    };
    let json = serde_json::to_value(&modern)?;
    assert_eq!(json["native_ssh_protocol"], 1);
    assert!(matches!(
        serde_json::from_value::<ServerEvent>(json)?,
        ServerEvent::Pong {
            id: 7,
            native_ssh_protocol: Some(1),
            ..
        }
    ));
    assert!(
        serde_json::to_value(&legacy)?
            .get("native_ssh_protocol")
            .is_none()
    );
    Ok(())
}

#[test]
fn tool_input_optional_id_preserves_legacy_wire_format() -> Result<()> {
    let legacy = parse_event_json(r#"{"type":"tool_input","delta":"{"}"#)?;
    assert!(matches!(&legacy, ServerEvent::ToolInput { id: None, delta } if delta == "{"));
    assert_eq!(
        serde_json::to_value(legacy)?,
        serde_json::json!({"type":"tool_input","delta":"{"})
    );
    let keyed = parse_event_json(r#"{"type":"tool_input","id":"a","delta":"{}"}"#)?;
    assert!(
        matches!(&keyed, ServerEvent::ToolInput { id: Some(id), delta } if id == "a" && delta == "{}")
    );
    assert_eq!(
        serde_json::to_value(keyed)?,
        serde_json::json!({"type":"tool_input","id":"a","delta":"{}"})
    );
    Ok(())
}
#[test]
fn token_usage_retains_optional_normalized_prompt_and_zero_receipt() -> Result<()> {
    for wire in [
        serde_json::json!({"type":"tokens","input":10,"output":5}),
        serde_json::json!({"type":"tokens","input":200,"output":20,"response_only":true}),
        serde_json::json!({"type":"tokens","input":10,"output":5,"cache_read_input":20,
            "prompt_tokens":30,"pricing":{"status":"metered","nanos":0}}),
        serde_json::json!({"type":"tokens","input":0,"output":0,"prompt_tokens":0,
            "pricing":{"status":"partial"}}),
    ] {
        let event: ServerEvent = serde_json::from_value(wire.clone())?;
        assert_eq!(serde_json::to_value(event)?, wire);
    }
    Ok(())
}

#[test]
fn context_cap_wire_roundtrip() -> Result<()> {
    for effective_budget in [None, Some(90_000)] {
        let mut wire = serde_json::json!({"type": "tokens", "input": 10, "output": 5});
        if let Some(budget) = effective_budget {
            wire["effective_budget"] = serde_json::json!(budget);
        }
        let decoded: ServerEvent = serde_json::from_value(wire)?;
        assert!(
            matches!(decoded, ServerEvent::TokenUsage { effective_budget: actual, .. } if actual == effective_budget)
        );
    }
    for cap in [None, Some(0), Some(100_000)] {
        let request = Request::SetContextCap {
            id: 1971,
            session_id: "s1".into(),
            max_context_tokens: cap,
        };
        let decoded = parse_request_json(&serde_json::to_string(&request)?)?;
        assert_eq!(decoded.id(), 1971);
        assert!(
            matches!(decoded, Request::SetContextCap { max_context_tokens, .. } if max_context_tokens == cap)
        );
        let event = ServerEvent::ContextCapChanged {
            id: 1971,
            session_id: "s1".into(),
            max_context_tokens: cap.filter(|n| *n != 0),
            effective_budget: 90_000,
        };
        let wire = serde_json::to_value(event)?;
        assert_eq!(wire["type"], "context_cap_changed");
        let decoded: ServerEvent = serde_json::from_value(wire)?;
        assert!(matches!(
            decoded,
            ServerEvent::ContextCapChanged {
                effective_budget: 90_000,
                ..
            }
        ));
    }
    Ok(())
}

#[test]
fn subscribe_and_resume_client_name_is_optional_and_compatible() {
    let old: Request = serde_json::from_str(r#"{"type":"subscribe","id":1}"#).unwrap();
    assert!(matches!(
        old,
        Request::Subscribe {
            client_name: None,
            ..
        }
    ));
    let new: Request =
        serde_json::from_str(r#"{"type":"subscribe","id":1,"client_name":"jcode-ios/1.0"}"#)
            .unwrap();
    assert!(
        matches!(new, Request::Subscribe { client_name: Some(ref n), .. } if n == "jcode-ios/1.0")
    );
    let resume: Request = serde_json::from_str(
        r#"{"type":"resume_session","id":2,"session_id":"s","client_name":"jcode-ios/1.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        resume,
        Request::ResumeSession {
            client_name: Some(_),
            ..
        }
    ));
    let json = serde_json::to_string(&old).unwrap();
    assert!(!json.contains("client_name"));
}

#[test]
fn claude_sign_in_route_preserves_attempt_and_explicit_proof_over_the_wire() -> Result<()> {
    let request = Request::SetRoute {
        id: 51,
        automatic_failover: false,
        retry_failed_input: false,
        selection: jcode_provider_core::RouteSelection {
            model: "claude-future-model".into(),
            runtime_key: jcode_provider_core::RuntimeKey::ClaudeOAuth,
            api_method: "claude-oauth@chosen".into(),
            provider_label: "Claude".into(),
            detail: String::new(),
        },
        verification: Some(jcode_provider_core::AuthRouteVerification {
            fingerprint: "opaque-grant-digest".into(),
            completion_path: std::path::PathBuf::from("/private/attempt/result.json"),
            attempt: "attempt-nonce".into(),
            previous_provider: "Anthropic".into(),
            previous_model: "claude-future-model".into(),
            previous_serving_account_label: Some("previous".into()),
            previous_account_scope: Some(jcode_provider_core::AccountScope::Default),
            previous_credential: Some(jcode_provider_core::ResolvedCredential::Oauth),
        }),
    };
    let wire = serde_json::to_string(&request)?;
    let Request::SetRoute {
        id: 51,
        verification: Some(verification),
        ..
    } = decode_request(&wire)?
    else {
        anyhow::bail!("missing verification");
    };
    assert_eq!(verification.attempt, "attempt-nonce");
    assert_eq!(
        verification.previous_account_scope,
        Some(jcode_provider_core::AccountScope::Default)
    );
    let mut legacy: serde_json::Value = serde_json::from_str(&wire)?;
    legacy["verification"]
        .as_object_mut()
        .unwrap()
        .remove("previous_account_scope");
    assert!(
        matches!(decode_request(&legacy.to_string())?, Request::SetRoute { verification: Some(proof), .. } if proof.previous_account_scope.is_none())
    );
    assert_eq!(
        verification.previous_serving_account_label.as_deref(),
        Some("previous")
    );
    for verified in [false, true] {
        let event = ServerEvent::AuthRouteVerified { id: 51, verified };
        let wire = serde_json::to_string(&event)?;
        assert!(
            matches!(serde_json::from_str::<ServerEvent>(&wire)?, ServerEvent::AuthRouteVerified { id: 51, verified: actual } if actual == verified)
        );
    }
    Ok(())
}
