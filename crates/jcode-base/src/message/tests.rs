use super::*;
use anyhow::{Result, anyhow};
use chrono::Utc;

#[test]
fn redaction_replacement_matches_legacy_for_borrowed_owned_and_capture_cases() {
    for pattern in [
        r"token-[A-Za-z0-9]+",
        r"(?m)^(API_KEY=)[^\r\n]+",
        r"不存在",
        r"^$",
    ] {
        let pattern = Regex::new(pattern).unwrap();
        for text in [
            "plain 🦀 output",
            "token-one token-two",
            "API_KEY=private\nnext line",
            "",
        ] {
            for replacement in ["[REDACTED_SECRET]", "${1}[REDACTED_SECRET]", "$$"] {
                let expected = pattern.replace_all(text, replacement).into_owned();
                let mut actual = text.to_owned();
                replace_redaction_matches(&mut actual, &pattern, replacement);
                assert_eq!(actual, expected);
            }
        }
    }
}

#[test]
fn redaction_replacement_reuses_large_unmatched_buffer() {
    let pattern = Regex::new(r"(?m)^(API_KEY=)[^\r\n]+").unwrap();
    let mut text = "ordinary diagnostic output\n".repeat(40_000);
    let pointer = text.as_ptr();
    let capacity = text.capacity();
    for _ in 0..50 {
        replace_redaction_matches(&mut text, &pattern, "${1}[REDACTED_SECRET]");
        assert_eq!(text.as_ptr(), pointer);
        assert_eq!(text.capacity(), capacity);
    }
    assert!(text.starts_with("ordinary diagnostic output\n"));
}

#[test]
#[ignore = "manual allocation-ownership and timing probe"]
fn redaction_no_match_copy_probe() {
    let pattern = Regex::new(r"(?m)^(API_KEY=)[^\r\n]+").unwrap();
    let source = "diagnostic token count, not a credential\n".repeat(27_000);
    let mut legacy = source.clone();
    let mut reused = source.clone();
    let mut legacy_replacements = 0;
    let mut reused_replacements = 0;
    let mut legacy_ns = 0;
    let mut reused_ns = 0;
    // Alternate order to avoid attributing all cache warming to one path.
    for iteration in 0..50 {
        for old in if iteration % 2 == 0 {
            [true, false]
        } else {
            [false, true]
        } {
            if old {
                let pointer = legacy.as_ptr();
                let at = std::time::Instant::now();
                legacy = pattern
                    .replace_all(&legacy, "${1}[REDACTED_SECRET]")
                    .into_owned();
                legacy_ns += at.elapsed().as_nanos();
                legacy_replacements += usize::from(pointer != legacy.as_ptr());
            } else {
                let pointer = reused.as_ptr();
                let at = std::time::Instant::now();
                replace_redaction_matches(&mut reused, &pattern, "${1}[REDACTED_SECRET]");
                reused_ns += at.elapsed().as_nanos();
                reused_replacements += usize::from(pointer != reused.as_ptr());
            }
        }
    }
    assert_eq!(legacy, source);
    assert_eq!(reused, source);
    assert_eq!(legacy_replacements, 50);
    assert_eq!(reused_replacements, 0);
    eprintln!(
        "redaction_no_match bytes={} iterations=50 legacy_storage_replacements={legacy_replacements} reused_storage_replacements={reused_replacements} legacy_ns={legacy_ns} reused_ns={reused_ns}",
        source.len()
    );
}

#[test]
fn sanitize_tool_id_alphanumeric_passthrough() {
    assert_eq!(
        sanitize_tool_id("toolu_01XFDUDYJgAACzvnptvVer6u"),
        "toolu_01XFDUDYJgAACzvnptvVer6u"
    );
    assert_eq!(sanitize_tool_id("call_abc123"), "call_abc123");
    assert_eq!(
        sanitize_tool_id("call_1234567890_9876543210"),
        "call_1234567890_9876543210"
    );
}

#[test]
fn generated_image_visual_context_blocks_attach_safe_image() {
    let dir = tempfile::tempdir().expect("temp dir");
    let image_path = dir.path().join("generated.png");
    ::image::RgbaImage::from_pixel(2, 1, ::image::Rgba([0, 255, 0, 255]))
        .save(&image_path)
        .expect("write png");

    let blocks = generated_image_visual_context_blocks(
        image_path.to_str().expect("utf8 path"),
        Some("/tmp/generated.json"),
        "png",
        Some("a small green generated image"),
    )
    .expect("safe generated image should attach");

    assert_eq!(blocks.len(), 2);
    match &blocks[0] {
        ContentBlock::Text { text, .. } => {
            assert!(text.starts_with("<system-reminder>"));
            assert!(text.contains("attached the image pixels as visual context"));
            assert!(text.contains("a small green generated image"));
        }
        other => panic!("expected text reminder, got {other:?}"),
    }
    match &blocks[1] {
        ContentBlock::Image { media_type, data } => {
            assert_eq!(media_type, "image/png");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .expect("valid base64 image");
            assert!(!bytes.is_empty());
        }
        other => panic!("expected image block, got {other:?}"),
    }
}

#[test]
fn generated_image_rendered_image_uses_inline_tool_anchor() {
    let dir = tempfile::tempdir().expect("temp dir");
    let image_path = dir.path().join("generated.png");
    ::image::RgbaImage::from_pixel(2, 1, ::image::Rgba([0, 255, 0, 255]))
        .save(&image_path)
        .expect("write png");

    let image = generated_image_rendered_image(
        "image_call_123",
        image_path.to_str().expect("utf8 path"),
        "png",
    )
    .expect("generated image should render inline");

    assert_eq!(image.media_type, "image/png");
    assert_eq!(image.label.as_deref(), image_path.to_str());
    assert_eq!(
        image.source,
        jcode_session_types::RenderedImageSource::ToolResult {
            tool_name: GENERATED_IMAGE_TOOL_NAME.to_string(),
        }
    );
    assert_eq!(
        image.anchor,
        Some(jcode_session_types::RenderedImageAnchor::ToolCall {
            id: "image_call_123".to_string(),
        })
    );
    assert!(
        !base64::engine::general_purpose::STANDARD
            .decode(&image.data)
            .expect("valid base64 image")
            .is_empty()
    );
}

#[test]
fn tool_call_intent_from_input_trims_optional_intent() {
    let input = serde_json::json!({
        "intent": "  Verify compact rendering  ",
        "command": "cargo test"
    });
    assert_eq!(
        ToolCall::intent_from_input(&input).as_deref(),
        Some("Verify compact rendering")
    );
    assert_eq!(
        ToolCall::intent_from_input(&serde_json::json!({"intent": "  "})),
        None
    );
}

#[test]
fn tool_call_normalizes_non_object_input_to_empty_object() {
    for input in [
        serde_json::Value::Null,
        serde_json::json!(20),
        serde_json::json!(false),
        serde_json::json!(["not", "an", "object"]),
        serde_json::json!("not an object"),
    ] {
        assert_eq!(
            ToolCall::normalize_input_to_object(input),
            serde_json::json!({})
        );
    }

    assert_eq!(
        ToolCall::normalize_input_to_object(serde_json::json!({"path":"README.md"})),
        serde_json::json!({"path":"README.md"})
    );
}

#[test]
fn tool_call_parses_empty_streamed_input_as_empty_object() {
    for raw in ["", "   "] {
        assert_eq!(
            ToolCall::parse_streamed_input_to_object(raw),
            serde_json::json!({}),
            "empty streamed input is a no-argument call: {raw:?}"
        );
    }

    assert_eq!(
        ToolCall::parse_streamed_input_to_object(r#"{"command":"echo ok"}"#),
        serde_json::json!({"command":"echo ok"})
    );
}

/// A model that streams `null` (or another non-object) for a tool's
/// arguments must get a validation error and schema correction, not a tool
/// run with silently empty arguments.
#[test]
fn tool_call_keeps_explicit_non_object_streamed_input_for_validation() {
    for (raw, kind) in [
        ("null", "null"),
        ("20", "number"),
        ("false", "boolean"),
        ("[]", "array"),
        ("\"oops\"", "string"),
    ] {
        let call = ToolCall {
            id: "call_non_object".to_string(),
            name: "bash".to_string(),
            input: ToolCall::parse_streamed_input_to_object(raw),
            intent: None,
            thought_signature: None,
        };
        let error = call
            .validation_error()
            .unwrap_or_else(|| panic!("{raw:?} must be rejected"));
        assert!(
            error.contains("arguments must be a JSON object") && error.contains(kind),
            "{raw:?}: {error}"
        );
    }
}

#[test]
fn tool_call_preserves_invalid_streamed_json_as_validation_error() {
    let input = ToolCall::parse_streamed_input_to_object("{");
    let call = ToolCall {
        id: "call_invalid_json".to_string(),
        name: "bash".to_string(),
        input,
        intent: None,
        thought_signature: None,
    };

    assert_eq!(
        call.validation_error().as_deref(),
        Some("Invalid tool call for 'bash': arguments must be a JSON object, got null.")
    );
}

#[test]
fn tool_call_validation_rejects_empty_name_and_non_object_input() {
    let empty_name = ToolCall {
        id: "call_1".to_string(),
        name: "".to_string(),
        input: serde_json::json!({}),
        intent: None,
        thought_signature: None,
    };
    assert_eq!(
        empty_name.validation_error().as_deref(),
        Some("Invalid tool call: tool name must not be empty.")
    );

    let primitive_args = ToolCall {
        id: "call_2".to_string(),
        name: "read".to_string(),
        input: serde_json::json!(20),
        intent: None,
        thought_signature: None,
    };
    assert_eq!(
        primitive_args.validation_error().as_deref(),
        Some("Invalid tool call for 'read': arguments must be a JSON object, got number.")
    );

    let valid = ToolCall {
        id: "call_3".to_string(),
        name: "read".to_string(),
        input: serde_json::json!({"path":"README.md"}),
        intent: None,
        thought_signature: None,
    };
    assert_eq!(valid.validation_error(), None);
}

#[test]
fn sanitize_tool_id_hyphens_passthrough() {
    assert_eq!(sanitize_tool_id("call-abc-123"), "call-abc-123");
    assert_eq!(
        sanitize_tool_id("tool_use-id_with-mixed"),
        "tool_use-id_with-mixed"
    );
}

#[test]
fn sanitize_tool_id_replaces_dots() {
    assert_eq!(
        sanitize_tool_id("chatcmpl-abc.def.ghi"),
        "chatcmpl-abc_def_ghi"
    );
    assert_eq!(sanitize_tool_id("call.123"), "call_123");
}

#[test]
fn sanitize_tool_id_replaces_colons() {
    assert_eq!(sanitize_tool_id("call:123:456"), "call_123_456");
}

#[test]
fn sanitize_tool_id_replaces_special_chars() {
    assert_eq!(
        sanitize_tool_id("id@with#special$chars"),
        "id_with_special_chars"
    );
    assert_eq!(sanitize_tool_id("id with spaces"), "id_with_spaces");
}

#[test]
fn sanitize_tool_id_empty_returns_unknown() {
    assert_eq!(sanitize_tool_id(""), "unknown");
}

#[test]
fn sanitize_tool_id_copilot_to_anthropic() {
    assert_eq!(
        sanitize_tool_id("chatcmpl-BF2xX.tool_call.0"),
        "chatcmpl-BF2xX_tool_call_0"
    );
}

#[test]
fn sanitize_tool_id_already_valid_unchanged() {
    let valid_ids = [
        "toolu_01XFDUDYJgAACzvnptvVer6u",
        "call_abc123",
        "fallback_text_call_call_1234567890_9876543210",
        "tool_123",
        "a",
        "A",
        "0",
        "_",
        "-",
        "a-b_c",
    ];
    for id in valid_ids {
        assert_eq!(sanitize_tool_id(id), id, "ID '{}' should be unchanged", id);
    }
}

#[test]
fn redact_secrets_redacts_known_direct_token_formats() {
    let input = "access=sk-ant-oat01-ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\nopenrouter=sk-or-v1-abcdefghijklmnopqrstuvwxyz0123456789\ngithub=ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123\n";
    let out = redact_secrets(input);
    assert!(!out.contains("sk-ant-oat01-"));
    assert!(!out.contains("sk-or-v1-"));
    assert!(!out.contains("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123"));
    assert!(out.matches("[REDACTED_SECRET]").count() >= 3);
}

#[test]
fn redact_secrets_redacts_obscurify_ai_keys() {
    let input =
        "direct=sk-obs1_abcdefghijklmnopqrstuvwxyz0123456789\nOBSCURIFY_API_KEY=short_secret\n";
    let out = redact_secrets(input);
    assert!(!out.contains("sk-obs1_"));
    assert!(!out.contains("short_secret"));
    assert!(out.contains("OBSCURIFY_API_KEY=[REDACTED_SECRET]"));
}

#[test]
fn redact_secrets_redacts_env_style_assignments() {
    let input = "OPENROUTER_API_KEY=sk-or-v1-abc123abc123abc123abc123\nOPENCODE_API_KEY=oc_test_secret\nOPENCODE_GO_API_KEY=ocgo_test_secret\nZAI_API_KEY=zai_secret\nCHUTES_API_KEY=chutes_secret\nCEREBRAS_API_KEY=cerebras_secret\nOPENAI_COMPAT_API_KEY=compat_secret\nCURSOR_API_KEY='my_cursor_secret_value'\nOPENAI_API_KEY=sk-test-openai-example\nAZURE_OPENAI_API_KEY=azure-openai-secret\n";
    let out = redact_secrets(input);
    assert!(out.contains("OPENROUTER_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("OPENCODE_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("OPENCODE_GO_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("ZAI_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("CHUTES_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("CEREBRAS_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("OPENAI_COMPAT_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("CURSOR_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("OPENAI_API_KEY=[REDACTED_SECRET]"));
    assert!(out.contains("AZURE_OPENAI_API_KEY=[REDACTED_SECRET]"));
    assert!(!out.contains("my_cursor_secret_value"));
}

#[test]
fn redact_secrets_redacts_runtime_key_assignment() {
    let key_var = "JCODE_OPENAI_COMPAT_API_KEY_NAME";
    let prev = jcode_env::var(key_var).ok();
    crate::env::set_var(key_var, "GROQ_API_KEY");

    let input = "GROQ_API_KEY=my_secret_token_value";
    let out = redact_secrets(input);
    assert_eq!(out, "GROQ_API_KEY=[REDACTED_SECRET]");

    if let Some(v) = prev {
        crate::env::set_var(key_var, v);
    } else {
        crate::env::remove_var(key_var);
    }
}

#[test]
fn redact_secrets_redacts_mixed_case_token_assignments() {
    let input = "my_token=ya29.ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let out = redact_secrets(input);
    assert!(out.contains("[REDACTED_SECRET]"));
    assert!(!out.contains("ya29.ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"));
}

#[test]
fn redact_secrets_leaves_normal_output_unchanged() {
    let input = "Found 5 files\nfn token_count(input: &str) -> usize { input.len() }\nNo auth errors\nDone.";
    assert_eq!(redact_secrets(input), input);
}

#[test]
fn redact_secrets_redacts_bearer_jwt_aws_and_private_keys() {
    let input = concat!(
        "Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123456789\n",
        // Split so the repo secret scanner does not flag this synthetic key.
        "aws=AKIA",
        "ABCDEFGHIJKLMNOP\n",
        "jwt=eyJabcdefghijk.abcdefghijkl.abcdefghijkl\n",
        "-----BEGIN PRIVATE KEY-----\nsecret-material\n-----END PRIVATE KEY-----\n",
    );
    let out = redact_secrets(input);
    assert!(!out.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
    assert!(!out.contains(concat!("AKIA", "ABCDEFGHIJKLMNOP")));
    assert!(!out.contains("eyJabcdefghijk"));
    assert!(!out.contains("secret-material"));
    assert!(out.matches("[REDACTED_SECRET]").count() >= 4);
}

#[test]
fn format_timestamp_is_stable_utc_rfc3339() -> Result<()> {
    let ts = chrono::DateTime::parse_from_rfc3339("2025-03-15T02:24:13.250Z")?.with_timezone(&Utc);
    assert_eq!(Message::format_timestamp(&ts), "2025-03-15T02:24:13.250Z");
    Ok(())
}

#[test]
fn with_timestamps_prepends_utc_prefix_to_user_text() -> Result<()> {
    let ts = chrono::DateTime::parse_from_rfc3339("2025-03-15T02:24:03Z")?.with_timezone(&Utc);
    let stamped = Message::with_timestamps(&[Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "hello".to_string(),
            cache_control: None,
        }]
        .into(),
        timestamp: Some(ts),
        tool_duration_ms: None,
    }]);
    let ContentBlock::Text { text, .. } = &stamped[0].content[0] else {
        return Err(anyhow!(
            "expected text block, got {:?}",
            stamped[0].content[0]
        ));
    };
    assert_eq!(text, "[2025-03-15T02:24:03.000Z] hello");
    Ok(())
}

#[test]
fn with_timestamps_adds_tool_timing_header_with_duration() -> Result<()> {
    let ts = chrono::DateTime::parse_from_rfc3339("2025-03-15T02:24:13Z")?.with_timezone(&Utc);
    let stamped = Message::with_timestamps(&[Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "call_1".to_string(),
            content: "ok".to_string(),
            is_error: None,
        }]
        .into(),
        timestamp: Some(ts),
        tool_duration_ms: Some(3_200),
    }]);
    let ContentBlock::ToolResult { content, .. } = &stamped[0].content[0] else {
        return Err(anyhow!(
            "expected tool result block, got {:?}",
            stamped[0].content[0]
        ));
    };
    assert_eq!(
        content,
        "[tool timing: start=2025-03-15T02:24:09.800Z finish=2025-03-15T02:24:13.000Z duration=3.2s] ok"
    );
    Ok(())
}

#[test]
fn with_timestamps_skips_internal_system_reminders() -> Result<()> {
    let ts = chrono::DateTime::parse_from_rfc3339("2025-03-15T02:24:13Z")?.with_timezone(&Utc);
    let original = Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "<system-reminder>\ninternal\n</system-reminder>".to_string(),
            cache_control: None,
        }]
        .into(),
        timestamp: Some(ts),
        tool_duration_ms: None,
    };
    let stamped = Message::with_timestamps(std::slice::from_ref(&original));
    let ContentBlock::Text { text, .. } = &stamped[0].content[0] else {
        return Err(anyhow!(
            "expected text block, got {:?}",
            stamped[0].content[0]
        ));
    };
    assert_eq!(text, "<system-reminder>\ninternal\n</system-reminder>");
    Ok(())
}

#[test]
fn ends_with_fresh_user_turn_accepts_plain_user_text() {
    let messages = vec![Message::user("hello")];
    assert!(ends_with_fresh_user_turn(&messages));
}

#[test]
fn ends_with_fresh_user_turn_rejects_trailing_tool_result() {
    let messages = vec![
        Message::user("hello"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_1".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({}),
                thought_signature: None,
            }]
            .into(),
            timestamp: Some(Utc::now()),
            tool_duration_ms: None,
        },
        Message::tool_result("call_1", "ok", false),
    ];
    assert!(!ends_with_fresh_user_turn(&messages));
}

#[test]
fn ends_with_fresh_user_turn_skips_internal_system_reminders() {
    let messages = vec![
        Message::user("hello"),
        Message::user("<system-reminder>\ninternal\n</system-reminder>"),
    ];
    assert!(ends_with_fresh_user_turn(&messages));
}

#[test]
fn ends_with_fresh_user_turn_rejects_assistant_tail() {
    let messages = vec![
        Message::user("hello"),
        Message::assistant_text("working on it"),
    ];
    assert!(!ends_with_fresh_user_turn(&messages));
}

#[test]
fn format_background_task_notification_markdown_uses_code_block_preview() {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "abc123".to_string(),
        tool_name: "bash".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Completed,
        exit_code: Some(0),
        output_preview: "[stderr] first line\n[stdout] second line\n".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 7.1,
        notify: true,
        wake: false,
    });

    assert!(
        rendered.contains("**Background task** `abc123` · `bash` · ✓ completed · 7.1s · exit 0")
    );
    assert!(rendered.contains("```text\n[stderr] first line\n[stdout] second line\n```"));
    assert!(rendered.contains("_Full output:_ `bg action=\"output\" task_id=\"abc123\"`"));
}

#[test]
fn strip_ansi_escape_sequences_removes_terminal_controls() {
    let input = concat!(
        "\u{1b}[32mgreen\u{1b}[39m ",
        "\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{7} ",
        "\u{1b}Pignored\u{1b}\\done",
    );

    assert_eq!(strip_ansi_escape_sequences(input), "green link done");
}

#[test]
fn format_input_shell_result_markdown_strips_ansi_from_output() {
    let rendered = format_input_shell_result_markdown(&InputShellResult {
        command: "cargo test".to_string(),
        cwd: None,
        output: "\u{1b}[32m✓\u{1b}[39m passes\n\u{1b}[2m12ms\u{1b}[22m\n".to_string(),
        exit_code: Some(0),
        duration_ms: 12,
        truncated: false,
        failed_to_start: false,
    });

    assert!(rendered.contains("  ✓ passes\n  12ms"));
    assert!(!rendered.contains('\u{1b}'));
    assert!(!rendered.contains("[32m"));
}

#[test]
fn format_background_task_notification_markdown_strips_ansi_from_preview() {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "ansi123".to_string(),
        tool_name: "bash".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Completed,
        exit_code: Some(0),
        output_preview: "\u{1b}[32m✓\u{1b}[39m passes\n\u{1b}[2m12ms\u{1b}[22m\n".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 0.1,
        notify: true,
        wake: false,
    });

    assert!(rendered.contains("```text\n✓ passes\n12ms\n```"));
    assert!(!rendered.contains('\u{1b}'));
    assert!(!rendered.contains("[32m"));
}

#[test]
fn format_background_task_notification_markdown_handles_empty_preview() {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "abc123".to_string(),
        tool_name: "bash".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Failed,
        exit_code: Some(9),
        output_preview: "\n\n".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 1.0,
        notify: true,
        wake: false,
    });

    assert!(rendered.contains("✗ failed"));
    assert!(rendered.contains("_No output captured._"));
}

#[test]
fn format_background_task_notification_markdown_highlights_failure_reason() -> Result<()> {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "build123".to_string(),
        tool_name: "selfdev-build".to_string(),
        display_name: Some("Build jcode".to_string()),
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Failed,
        exit_code: Some(101),
        output_preview: "[stderr]    Compiling jcode\nsccache: Compile terminated by signal 15\n[stderr] error: could not compile `jcode` (lib)".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 62.5,
        notify: true,
        wake: false,
    });

    assert!(rendered.contains("_Failure:_ sccache: Compile terminated by signal 15"));
    let parsed = parse_background_task_notification_markdown(&rendered)
        .ok_or_else(|| anyhow!("failure notification should parse"))?;
    assert_eq!(
        parsed.failure_summary.as_deref(),
        Some("sccache: Compile terminated by signal 15")
    );
    Ok(())
}

#[test]
fn format_background_task_notification_markdown_renders_superseded_status() {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "abc123".to_string(),
        tool_name: "selfdev-build".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Superseded,
        exit_code: Some(0),
        output_preview: "Build completed, but source changed before activation".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 5.0,
        notify: true,
        wake: false,
    });

    assert!(rendered.contains("↻ superseded"));
    assert!(rendered.contains("exit 0"));
    assert!(rendered.contains("source changed before activation"));
}

#[test]
fn format_background_task_progress_markdown_uses_compact_multiline_layout() {
    let rendered = format_background_task_progress_markdown(&BackgroundTaskProgressEvent {
        task_id: "bgprogress".to_string(),
        tool_name: "bash".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        progress: crate::bus::BackgroundTaskProgress {
            kind: crate::bus::BackgroundTaskProgressKind::Determinate,
            percent: Some(42.0),
            message: Some("Running tests".to_string()),
            current: Some(21),
            total: Some(50),
            unit: Some("tests".to_string()),
            eta_seconds: None,
            updated_at: Utc::now().to_rfc3339(),
            source: crate::bus::BackgroundTaskProgressSource::Reported,
        },
    });

    assert!(rendered.starts_with("**Background task progress** `bgprogress` · `bash`\n\n"));
    assert!(rendered.contains("42% · Running tests"));
    assert!(rendered.contains("(reported)"));
}

#[test]
fn background_task_notifications_include_display_name_when_available() -> Result<()> {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "abc123".to_string(),
        tool_name: "bash".to_string(),
        display_name: Some("Run integration tests".to_string()),
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Completed,
        exit_code: Some(0),
        output_preview: "done".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 7.1,
        notify: true,
        wake: false,
    });

    assert!(
        rendered.contains(
            "**Background task** `abc123` · `Run integration tests` (`bash`) · ✓ completed"
        )
    );
    let parsed = parse_background_task_notification_markdown(&rendered)
        .ok_or_else(|| anyhow!("named background task notification should parse"))?;
    assert_eq!(parsed.tool_name, "bash");
    assert_eq!(
        parsed.display_name.as_deref(),
        Some("Run integration tests")
    );
    Ok(())
}

#[test]
fn background_task_progress_notifications_include_display_name_when_available() -> Result<()> {
    let rendered = format_background_task_progress_markdown(&BackgroundTaskProgressEvent {
        task_id: "bgprogress".to_string(),
        tool_name: "bash".to_string(),
        display_name: Some("Run integration tests".to_string()),
        session_id: "session".to_string(),
        progress: crate::bus::BackgroundTaskProgress {
            kind: crate::bus::BackgroundTaskProgressKind::Determinate,
            percent: Some(42.0),
            message: Some("Running tests".to_string()),
            current: Some(21),
            total: Some(50),
            unit: Some("tests".to_string()),
            eta_seconds: None,
            updated_at: Utc::now().to_rfc3339(),
            source: crate::bus::BackgroundTaskProgressSource::Reported,
        },
    });

    assert!(rendered.starts_with(
        "**Background task progress** `bgprogress` · `Run integration tests` (`bash`)\n\n"
    ));
    let parsed = parse_background_task_progress_notification_markdown(&rendered)
        .ok_or_else(|| anyhow!("named progress notification should parse"))?;
    assert_eq!(parsed.tool_name, "bash");
    assert_eq!(
        parsed.display_name.as_deref(),
        Some("Run integration tests")
    );
    assert_eq!(parsed.summary, "42% · Running tests");
    Ok(())
}

#[test]
fn parse_background_task_progress_notification_extracts_card_fields() -> Result<()> {
    let parsed = parse_background_task_progress_notification_markdown(
        "**Background task progress** `bgprogress` · `bash`\n\n[#####-------] 42% · Running tests (reported)",
    )
    .ok_or_else(|| anyhow!("progress notification should parse"))?;

    assert_eq!(parsed.task_id, "bgprogress");
    assert_eq!(parsed.tool_name, "bash");
    assert_eq!(parsed.display_name, None);
    assert_eq!(parsed.summary, "42% · Running tests");
    assert_eq!(parsed.source.as_deref(), Some("reported"));
    assert_eq!(parsed.percent, Some(42.0));
    Ok(())
}

#[test]
fn parse_background_task_progress_notification_supports_legacy_inline_layout() -> Result<()> {
    let parsed = parse_background_task_progress_notification_markdown(
        "**Background task progress** `bgprogress` · `bash` · Release run in_progress: - 7/8 jobs completed (reported)",
    )
    .ok_or_else(|| anyhow!("legacy progress notification should parse"))?;

    assert_eq!(parsed.task_id, "bgprogress");
    assert_eq!(parsed.tool_name, "bash");
    assert_eq!(parsed.display_name, None);
    assert_eq!(
        parsed.summary,
        "Release run in_progress: - 7/8 jobs completed"
    );
    assert_eq!(parsed.source.as_deref(), Some("reported"));
    assert_eq!(parsed.percent, None);
    Ok(())
}

#[test]
fn description_token_estimate_uses_chars_per_token_heuristic() {
    let def = ToolDefinition {
        name: "read".to_string(),
        description: "abcdwxyz".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
        defer_loading: false,
    };

    assert_eq!(def.description_token_estimate(), 2);
}

#[test]
fn parse_background_task_notification_keeps_paragraphs_inside_the_fence() {
    let preview = "building\n\n_Failure:_ example from a test\n\n_Full output:_ `not a command`\n\n[stderr] error: bad input";
    let body = format!(
        "**Background task** `id` · `bash` · ✗ failed · 1.0s · exit 1\n\n_Failure:_ bad input\n\n```text\n{preview}\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"id\"`"
    );
    for body in [body.clone(), body.replace('\n', "\r\n")] {
        let parsed = parse_background_task_notification_markdown(&body).unwrap();
        assert_eq!(parsed.failure_summary.as_deref(), Some("bad input"));
        assert_eq!(parsed.preview.as_deref(), Some(preview));
        assert_eq!(
            parsed.full_output_command,
            "bg action=\"output\" task_id=\"id\""
        );
    }
}

#[test]
fn parse_background_task_notification_markdown_extracts_fields() -> Result<()> {
    let rendered = format_background_task_notification_markdown(&BackgroundTaskCompleted {
        task_id: "abc123".to_string(),
        tool_name: "bash".to_string(),
        display_name: None,
        session_id: "session".to_string(),
        status: BackgroundTaskStatus::Completed,
        exit_code: Some(0),
        output_preview: "[stderr] first line\n[stdout] second line\n".to_string(),
        output_file: std::path::PathBuf::from("/tmp/output.log"),
        duration_secs: 7.1,
        notify: true,
        wake: false,
    });

    let parsed = parse_background_task_notification_markdown(&rendered)
        .ok_or_else(|| anyhow!("background task notification should parse"))?;
    assert_eq!(parsed.task_id, "abc123");
    assert_eq!(parsed.tool_name, "bash");
    assert_eq!(parsed.display_name, None);
    assert_eq!(parsed.status, "✓ completed");
    assert_eq!(parsed.duration, "7.1s");
    assert_eq!(parsed.exit_label, "exit 0");
    assert_eq!(parsed.failure_summary, None);
    assert_eq!(
        parsed.preview.as_deref(),
        Some("[stderr] first line\n[stdout] second line")
    );
    assert_eq!(
        parsed.full_output_command,
        "bg action=\"output\" task_id=\"abc123\""
    );
    Ok(())
}

#[test]
fn streamed_claude_thinking_keeps_unsigned_and_incomplete_blocks_history_only() {
    let mut reasoning = StreamedReasoning::new("Claude", true);
    let mut items = provider_native::ProviderNativeItems::default();
    reasoning.push_text("unsigned");
    reasoning.end_block(0, &mut items);
    items.push(
        0,
        "anthropic".into(),
        serde_json::json!({"type":"server_tool_use"}),
    );
    reasoning.push_text("signed");
    reasoning.push_signature("complete");
    reasoning.end_block(0, &mut items);
    reasoning.push_text("partial");
    reasoning.push_signature("incomplete");
    let mut blocks = items.interleave("");
    reasoning.append_remaining(&mut blocks);
    assert!(matches!(blocks.as_slice(), [
        ContentBlock::ReasoningTrace { text: first },
        ContentBlock::ProviderNative { .. },
        ContentBlock::AnthropicThinking { thinking, signature },
        ContentBlock::ReasoningTrace { text: last },
    ] if first == "unsigned" && thinking == "signed" && signature == "complete" && last == "partial"));
    assert_eq!(reasoning.text(), "unsignedsignedpartial");
}

#[test]
fn streamed_thinking_leaves_other_routes_and_replay_opt_out_unchanged() {
    for (provider, replay) in [("Claude", false), ("openai", true), ("openrouter", true)] {
        let mut reasoning = StreamedReasoning::new(provider, replay);
        let mut items = provider_native::ProviderNativeItems::default();
        for text in ["first", "second"] {
            reasoning.push_text(text);
            reasoning.push_signature("ignored");
            reasoning.end_block(0, &mut items);
        }
        assert!(items.is_empty());
        let mut actual = Vec::new();
        reasoning.append_remaining(&mut actual);
        let mut expected = Vec::new();
        push_reasoning_blocks(&mut expected, provider, "firstsecond", None, replay);
        assert_eq!(actual, expected, "{provider}");
    }
}

#[test]
fn push_reasoning_blocks_always_captures_history() {
    // seal/claude-api (replay disabled) must still persist a history trace.
    let mut blocks = Vec::new();
    push_reasoning_blocks(&mut blocks, "anthropic", "thinking about X", None, false);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::ReasoningTrace { text } => assert_eq!(text, "thinking about X"),
        other => panic!("expected ReasoningTrace, got {other:?}"),
    }
}

#[test]
fn push_reasoning_blocks_anthropic_signed_replay() {
    let mut blocks = Vec::new();
    push_reasoning_blocks(
        &mut blocks,
        "anthropic",
        "signed thought",
        Some("sig"),
        true,
    );
    // Signed thinking is replayable AND readable, so no extra trace is needed.
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::AnthropicThinking {
            thinking,
            signature,
        } => {
            assert_eq!(thinking, "signed thought");
            assert_eq!(signature, "sig");
        }
        other => panic!("expected AnthropicThinking, got {other:?}"),
    }
}

#[test]
fn push_reasoning_blocks_claude_route_signed_replay() {
    let mut blocks = Vec::new();
    push_reasoning_blocks(&mut blocks, "Claude", "signed thought", Some("sig"), true);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::AnthropicThinking {
            thinking,
            signature,
        } => {
            assert_eq!(thinking, "signed thought");
            assert_eq!(signature, "sig");
        }
        other => panic!("expected AnthropicThinking, got {other:?}"),
    }
    assert!(crate::provider::stores_reasoning_content_for_context(
        "Claude"
    ));
}

#[test]
fn push_reasoning_blocks_anthropic_unsigned_falls_back_to_trace() {
    let mut blocks = Vec::new();
    // Replay requested but no signature: cannot replay, must still keep history.
    push_reasoning_blocks(&mut blocks, "anthropic", "unsigned thought", None, true);
    assert_eq!(blocks.len(), 1);
    assert!(matches!(blocks[0], ContentBlock::ReasoningTrace { .. }));
}

#[test]
fn push_reasoning_blocks_openai_keeps_readable_trace() {
    let mut blocks = Vec::new();
    // OpenAI native reasoning is encrypted/unreadable, so a readable trace is
    // always added for history regardless of replay setting.
    push_reasoning_blocks(&mut blocks, "openai", "openai reasoning", None, true);
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        ContentBlock::ReasoningTrace { text } => assert_eq!(text, "openai reasoning"),
        other => panic!("expected ReasoningTrace, got {other:?}"),
    }
}

#[test]
fn push_reasoning_blocks_openrouter_replay_is_readable() {
    let mut blocks = Vec::new();
    push_reasoning_blocks(&mut blocks, "openrouter", "or reasoning", None, true);
    // OpenRouter stores a readable Reasoning block, which doubles as history.
    assert_eq!(blocks.len(), 1);
    assert!(matches!(blocks[0], ContentBlock::Reasoning { .. }));
}

#[test]
fn push_reasoning_blocks_skips_empty() {
    let mut blocks = Vec::new();
    push_reasoning_blocks(&mut blocks, "anthropic", "", None, false);
    assert!(blocks.is_empty());
}

#[test]
fn reasoning_trace_serde_round_trip() {
    let block = ContentBlock::ReasoningTrace {
        text: "persisted reasoning".to_string(),
    };
    let json = serde_json::to_string(&block).expect("serialize");
    assert!(json.contains("\"type\":\"reasoning_trace\""), "json={json}");
    let parsed: ContentBlock = serde_json::from_str(&json).expect("deserialize");
    match parsed {
        ContentBlock::ReasoningTrace { text } => assert_eq!(text, "persisted reasoning"),
        other => panic!("expected ReasoningTrace, got {other:?}"),
    }
}

#[test]
fn format_background_task_stalled_markdown_renders_tail_and_guidance() {
    let rendered =
        format_background_task_stalled_markdown(&jcode_background_types::BackgroundTaskStalled {
            elapsed_review: false,
            task_id: "stall01".to_string(),
            tool_name: "bash".to_string(),
            display_name: Some("long training run".to_string()),
            session_id: "session".to_string(),
            stall_wake_seconds: 300,
            running_secs: 1234.5,
            output_tail: "epoch 3/10\nloss 0.42\n".to_string(),
            output_file: std::path::PathBuf::from("/tmp/output.log"),
            notify: true,
            wake: true,
        });

    assert!(rendered.contains(
        "**Background task stalled** `stall01` · `long training run` (`bash`) · no output or progress for 300s (running 1234s total)"
    ));
    assert!(rendered.contains("```text\nepoch 3/10\nloss 0.42\n```"));
    assert!(rendered.contains("bg action=\"status\" task_id=\"stall01\""));
    assert!(rendered.contains("bg action=\"cancel\" task_id=\"stall01\""));
    assert!(rendered.contains("re-arms if output resumes"));
}

#[test]
fn format_background_task_stalled_markdown_handles_empty_tail() {
    let rendered =
        format_background_task_stalled_markdown(&jcode_background_types::BackgroundTaskStalled {
            elapsed_review: false,
            task_id: "stall02".to_string(),
            tool_name: "bash".to_string(),
            display_name: None,
            session_id: "session".to_string(),
            stall_wake_seconds: 60,
            running_secs: 61.0,
            output_tail: String::new(),
            output_file: std::path::PathBuf::from("/tmp/output.log"),
            notify: true,
            wake: true,
        });

    assert!(rendered.contains(
        "**Background task stalled** `stall02` · `bash` · no output or progress for 60s"
    ));
    assert!(rendered.contains("_No output captured yet._"));
}

#[test]
fn elapsed_review_reports_runtime_without_claiming_silence() {
    let message =
        format_background_task_stalled_markdown(&jcode_background_types::BackgroundTaskStalled {
            elapsed_review: true,
            task_id: "active".into(),
            tool_name: "bash".into(),
            display_name: None,
            session_id: "session".into(),
            stall_wake_seconds: 60,
            running_secs: 65.0,
            output_tail: "step 3".into(),
            output_file: Default::default(),
            notify: true,
            wake: true,
        });
    for expected in [
        "elapsed review",
        "running 65s",
        "step 3",
        "slow step",
        "without restarting",
    ] {
        assert!(message.contains(expected), "{message}");
    }
    assert!(!message.contains("stalled") && !message.contains("no output or progress"));
}

#[test]
fn redact_preview_secrets_handles_inline_and_truncated_credentials() {
    // A collapsed, truncated status preview: the assignment is mid-line and
    // the token is cut short, so the line-anchored patterns never match.
    let preview = "please deploy to prod with DB_PASSWORD=hunter2hunter2 and api-key: abc123def then use sk-ant-oat01-ABCDE...";
    let out = redact_preview_secrets(preview);
    assert!(!out.contains("hunter2"), "{out}");
    assert!(!out.contains("abc123def"), "{out}");
    assert!(!out.contains("sk-ant-oat01"), "{out}");
    assert!(out.contains("DB_PASSWORD=[REDACTED_SECRET]"), "{out}");
    assert!(out.starts_with("please deploy to prod with"), "{out}");

    let url = redact_preview_secrets("clone https://bot:s3cr3tvalue@git.example.com/repo.git");
    assert!(!url.contains("s3cr3tvalue"), "{url}");
    assert!(url.contains("git.example.com/repo.git"), "{url}");

    let quoted = redact_preview_secrets("set token = \"two words\" now");
    assert!(!quoted.contains("two words"), "{quoted}");
    assert!(quoted.ends_with("now"), "{quoted}");
}

#[test]
fn redact_preview_secrets_leaves_ordinary_prose_alone() {
    for text in [
        "Fix the tokenizer: it drops the last token",
        "investigate password reset flow and cookie banner",
        "review PR #42 at https://github.com/1jehuang/jcode/pull/42",
        "skip flaky test in secret_store.rs",
    ] {
        assert_eq!(redact_preview_secrets(text), text);
    }
}
