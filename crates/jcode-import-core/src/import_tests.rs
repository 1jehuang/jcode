use super::*;

    #[test]
    fn clean_optional_text_trims_and_drops_empty() {
        assert_eq!(
            clean_optional_text(Some("  hello  ".into())),
            Some("hello".into())
        );
        assert_eq!(clean_optional_text(Some("   ".into())), None);
        assert_eq!(clean_optional_text(None), None);
    }

    #[test]
    fn cursor_session_id_from_path_uses_uuid_stem() {
        let path = Path::new(
            "/home/u/.cursor/projects/demo/agent-transcripts/\
11111111-2222-3333-4444-555555555555/11111111-2222-3333-4444-555555555555.jsonl",
        );
        assert_eq!(
            cursor_session_id_from_path(path),
            "11111111-2222-3333-4444-555555555555"
        );
        // Non-UUID stems fall back to a stable hash (hex, 16 chars).
        let other = Path::new("/tmp/not-a-uuid.jsonl");
        let id = cursor_session_id_from_path(other);
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn cursor_cwd_decodes_project_dir_with_hyphenated_segment() {
        // The greedy decoder commits prefixes that exist on disk and rejoins the
        // rest with literal hyphens. With no real dirs it returns the all-slash
        // best-effort decode of the first segment plus a hyphen-joined tail.
        let decoded = cursor_cwd_from_project_dir("tmp-cursor-demo").unwrap();
        assert!(
            decoded.starts_with('/'),
            "decoded path must be absolute: {decoded}"
        );
        assert!(decoded.contains("tmp"));
        assert_eq!(cursor_cwd_from_project_dir("projects"), None);
        assert_eq!(cursor_cwd_from_project_dir("empty-window"), None);
    }

    #[test]
    fn cursor_cwd_from_transcript_path_walks_to_project_dir() {
        let path =
            Path::new("/home/u/.cursor/projects/Users-alex-Repo/agent-transcripts/abc/abc.jsonl");
        let cwd = cursor_cwd_from_transcript_path(path).unwrap();
        assert!(cwd.starts_with('/'));
        assert!(cwd.contains("Users"));
    }

    #[test]
    fn cursor_subagent_transcripts_are_detected() {
        let subagent = Path::new(
            "/home/u/.cursor/projects/demo/agent-transcripts/parent/subagents/child.jsonl",
        );
        assert!(is_cursor_subagent_transcript(subagent));
        let top_level =
            Path::new("/home/u/.cursor/projects/demo/agent-transcripts/parent/parent.jsonl");
        assert!(!is_cursor_subagent_transcript(top_level));
    }

    #[test]
    fn load_cursor_external_session_skips_subagent_transcripts() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "jcode-cursor-subagent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sub_dir = dir.join("projects/demo/agent-transcripts/parent/subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let path = sub_dir.join("child.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{{\"role\":\"user\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"subagent work\"}}]}}}}"
        )
        .unwrap();
        drop(file);
        assert!(
            load_cursor_external_session(&path, false)
                .unwrap()
                .is_none(),
            "subagent transcripts should be skipped"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_cursor_external_session_parses_content_blocks() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!(
            "jcode-cursor-loader-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let session_dir = dir.join("projects/demo/agent-transcripts/abc");
        std::fs::create_dir_all(&session_dir).unwrap();
        let path = session_dir.join("abc.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{{\"role\":\"user\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hello cursor\"}}]}}}}"
        )
        .unwrap();
        writeln!(
            file,
            "{{\"role\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hi there\"}}]}}}}"
        )
        .unwrap();
        drop(file);

        let record = load_cursor_external_session(&path, false)
            .unwrap()
            .expect("cursor record");
        assert_eq!(record.source, "cursor");
        assert_eq!(record.provider_key.as_deref(), Some("cursor"));
        assert_eq!(record.messages.len(), 2);
        assert_eq!(record.messages[0].role, "user");
        assert!(record.messages[0].text.contains("hello cursor"));
        assert_eq!(record.title.as_deref(), Some("hello cursor"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_text_from_blocks_joins_textual_content() {
        let content = ClaudeCodeContent::Blocks(vec![
            ClaudeCodeContentBlock::Text {
                text: " hello ".into(),
            },
            ClaudeCodeContentBlock::Thinking {
                thinking: " thought ".into(),
                _signature: None,
            },
            ClaudeCodeContentBlock::ToolResult {
                tool_use_id: "tool".into(),
                content: " result ".into(),
                is_error: None,
            },
            ClaudeCodeContentBlock::Unknown,
        ]);
        assert_eq!(
            claude_text_from_content(&content),
            Some("hello\nthought\nresult".into())
        );
    }

    #[test]
    fn ordered_claude_entries_follow_parent_chain() {
        let jsonl = [
            r#"{"type":"assistant","uuid":"b","parentUuid":"a","message":{"role":"assistant","content":"there"}}"#,
            r#"{"type":"user","uuid":"a","message":{"role":"user","content":"hi"}}"#,
        ];
        let entries = jsonl
            .iter()
            .map(|line| serde_json::from_str::<ClaudeCodeEntry>(line).unwrap())
            .collect::<Vec<_>>();
        let ordered = ordered_claude_code_message_entries(&entries);
        assert_eq!(
            ordered
                .iter()
                .map(|entry| entry.uuid.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("a"), Some("b")]
        );
    }

    #[test]
    fn tool_result_content_accepts_array_blocks() {
        // Newer/macOS Claude Code writes tool_result.content as an array of
        // content blocks. The entry must still parse (not be dropped) and the
        // array must flatten to its textual content.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"hello world"}]}]}}"#;
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line)
            .expect("entry with array tool_result content should parse");
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        match &blocks[0] {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "hello world");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_content_accepts_string() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"plain"}]}}"#;
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line).unwrap();
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        match &blocks[0] {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, "plain"),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn ordered_claude_entries_sort_broken_chain_roots_by_timestamp() {
        // Real-data shape (session b18f57b9): the assistant reply has a
        // parentUuid that is NOT present in the file, so both entries are
        // "roots". The user prompt has an earlier timestamp than the assistant
        // reply, so it must come first even though it appears second in the
        // file.
        let jsonl = [
            r#"{"type":"assistant","uuid":"b","parentUuid":"missing","timestamp":"2026-06-25T23:37:31.001Z","message":{"role":"assistant","content":"Not logged in"}}"#,
            r#"{"type":"user","uuid":"a","timestamp":"2026-06-25T23:37:30.839Z","message":{"role":"user","content":"hi"}}"#,
        ];
        let entries = jsonl
            .iter()
            .map(|line| serde_json::from_str::<ClaudeCodeEntry>(line).unwrap())
            .collect::<Vec<_>>();
        let ordered = ordered_claude_code_message_entries(&entries);
        assert_eq!(
            ordered
                .iter()
                .map(|entry| entry.uuid.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("a"), Some("b")],
            "earlier-timestamped user prompt should precede the assistant reply"
        );
    }

    #[test]
    fn claude_title_candidate_skips_command_wrappers() {
        assert_eq!(
            claude_title_candidate("<local-command-caveat>Caveat: The messages below..."),
            None
        );
        assert_eq!(
            claude_title_candidate("<command-name>/model</command-name>"),
            None
        );
        assert_eq!(
            claude_title_candidate(
                "<local-command-stdout>Set model to Opus</local-command-stdout>"
            ),
            None
        );
        assert_eq!(claude_title_candidate("   "), None);
        assert_eq!(
            claude_title_candidate("can you fix my jcode server version?"),
            Some("can you fix my jcode server version?".into())
        );
    }

    #[test]
    fn imported_pi_id_is_stable_and_prefixed() {
        assert_eq!(
            imported_pi_session_id("/tmp/session"),
            imported_pi_session_id("/tmp/session")
        );
        assert!(imported_pi_session_id("/tmp/session").starts_with("imported_pi_"));
    }

    #[test]
    fn collect_recent_files_returns_empty_for_zero_limit() {
        assert!(collect_recent_files_recursive(Path::new("."), "rs", 0).is_empty());
    }

    #[test]
    fn extract_external_text_respects_include_tools() {
        let value = serde_json::json!([
            {"type": "text", "text": " hello "},
            {"type": "tool_result", "content": " tool output "}
        ]);
        assert_eq!(extract_external_text_from_json(&value, false), "hello");
        assert_eq!(
            extract_external_text_from_json(&value, true),
            "hello\ntool output"
        );
    }

    #[test]
    fn extract_text_from_json_collects_nested_text() {
        let value = serde_json::json!({
            "type": "message",
            "content": [
                {"type": "text", "text": " hello "},
                {"title": "ignored title", "other": " world "}
            ]
        });
        assert_eq!(
            extract_text_from_json_value(&value),
            "hello ignored title world"
        );
    }

    #[test]
    fn codex_title_candidate_filters_environment_noise() {
        assert_eq!(
            codex_title_candidate("<environment_context> Build feature"),
            Some("Build feature".into())
        );
        assert_eq!(
            codex_title_candidate(
                "# AGENTS.md instructions
Do x"
            ),
            None
        );
    }

    fn tool_result_block(line: &str) -> ClaudeCodeContentBlock {
        let entry = serde_json::from_str::<ClaudeCodeEntry>(line)
            .expect("entry should parse regardless of tool_result content shape");
        let ClaudeCodeContent::Blocks(blocks) = entry.message.unwrap().content else {
            panic!("expected block content");
        };
        blocks.into_iter().next().expect("at least one block")
    }

    #[test]
    fn tool_result_content_accepts_plain_string() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"plain"}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, "plain"),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_content_accepts_array_text_blocks() {
        // Newer/macOS Claude Code writes tool_result.content as an array of
        // content blocks. The entry must still parse and flatten to text.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"hello"},{"type":"text","text":"world"}]}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "hello\nworld");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_image_block_becomes_placeholder_not_base64() {
        // Image tool_result content must not leak its base64 payload into the
        // imported transcript; it collapses to a compact `[image]` placeholder.
        let blob = "Q".repeat(120_000);
        let line = format!(
            r#"{{"type":"user","uuid":"u1","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{blob}"}}}}]}}]}}}}"#
        );
        match tool_result_block(&line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "[image]");
                assert!(
                    !content.contains('Q'),
                    "base64 image data leaked into tool_result text"
                );
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_mixed_text_and_image_blocks() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"text","text":"see this"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, "see this\n[image]");
            }
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_null_content_keeps_entry_alive() {
        // A null/missing content must not drop the whole JSONL entry.
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":null}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, ""),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }

    #[test]
    fn tool_result_missing_content_defaults_to_empty() {
        let line = r#"{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1"}]}}"#;
        match tool_result_block(line) {
            ClaudeCodeContentBlock::ToolResult { content, .. } => assert_eq!(content, ""),
            other => panic!("expected tool_result, got {other:?}"),
        }
    }
