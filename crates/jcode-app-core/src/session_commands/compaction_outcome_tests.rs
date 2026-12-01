//! Purpose: Verify /compact focus reaches the native and text summary requests as user text, focus bounds, status-block data on success, refusal reasons, the Busy lock outcome and mode round trips.
//! Invariants: Fake providers never reach the network; summary-running tests use the isolated JCODE_HOME and JCODE_TEST_SESSION helper.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/compaction_outcome_tests.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction.rs
//! ├── crates/jcode-app-core/src/session_commands/compaction_tests.rs
//! ├── crates/jcode-base/src/message.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! └── external: tokio [test]

use super::*;

#[test]
fn focus_reaches_native_and_text_summary_requests_as_user_text() {
    in_runtime(async {
        let messages = history();
        let mut manager = CompactionManager::new().with_budget(1_000);
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let fake = Arc::new(Fake {
            compacts: true,
            summary_ok: true,
            model: "model-a",
            seen: seen.clone(),
        });
        let outcome = run_text(&mut manager, fake, &messages, "keep the auth bug details");
        let CommandOutcome::Completed { data, .. } = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(data["focus"], "keep the auth bug details");
        settle(&mut manager, &messages).await;
        let seen = seen.lock().unwrap().clone();
        let quoted = "<user_focus>\nkeep the auth bug details\n</user_focus>";
        // Native input ends with the focus as a user message.
        assert!(seen[0].starts_with("native:"), "{seen:?}");
        assert!(seen[0].contains(r#""role":"user""#), "{}", seen[0]);
        assert!(seen[0].contains("keep the auth bug details"), "{}", seen[0]);
        // Text fallback: focus is quoted in the user prompt after the conversation,
        // never in the system instructions.
        let system = seen.iter().find(|s| s.starts_with("system:")).unwrap();
        assert!(!system.contains("auth bug"), "{system}");
        let prompt = seen.iter().find(|s| s.starts_with("prompt:")).unwrap();
        assert!(prompt.contains(quoted), "{prompt}");
        assert!(prompt.find("0 xxx").unwrap() < prompt.find(quoted).unwrap());
        assert_eq!(manager.compacted_count(), 19);
    });
}

#[test]
fn focus_is_bounded_and_unfocused_runs_send_no_focus() {
    in_runtime(async {
        let messages = history();
        let mut manager = CompactionManager::new().with_budget(1_000);
        let long = "x".repeat(MAX_FOCUS_CHARS + 1);
        let outcome = run_text(&mut manager, provider(true, true), &messages, &long);
        assert_eq!(key(&outcome), "command.session.compact.focus_too_long");
        assert!(!manager.is_compacting());

        let seen: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let fake = Arc::new(Fake {
            compacts: true,
            summary_ok: true,
            model: "model-a",
            seen: seen.clone(),
        });
        let outcome = run_text(&mut manager, fake, &messages, "");
        assert_eq!(key(&outcome), "command.session.compact.started");
        settle(&mut manager, &messages).await;
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|s| !s.contains("user_focus")),
            "unfocused run must not add a focus section"
        );
    });
}

#[test]
fn success_carries_the_status_block_fields() {
    in_runtime(async {
        let messages = history();
        let mut manager = CompactionManager::new().with_budget(1_000);
        let outcome = run(
            &mut manager,
            provider(true, true),
            &messages,
            &invoke(&[], None),
        );
        let CommandOutcome::Completed { data, receipts, .. } = &outcome else {
            panic!("{outcome:?}");
        };
        let budget = &data["budget"];
        assert_eq!(budget["active_messages"], 30);
        assert_eq!(budget["context_limit"], 1_000);
        assert_eq!(budget["has_summary"], false);
        assert_eq!(budget["compacting"], false);
        for field in [
            "total_turns",
            "effective_tokens",
            "estimated_tokens",
            "usage",
        ] {
            assert!(!budget[field].is_null(), "{field} missing: {budget}");
        }
        assert!(data["focus"].is_null());
        assert_eq!(receipts[0].committed_effects, ["compaction.started"]);
        let lines = compact_status_lines(budget);
        assert!(lines.starts_with("• Messages: 30 (active), "), "{lines}");
        assert!(lines.contains("/ 1k ("), "{lines}");
        assert!(lines.ends_with("• Compacting: no"), "{lines}");
        settle(&mut manager, &messages).await;
    });
}

#[test]
fn refused_run_keeps_the_reason_and_budget() {
    let messages: Vec<Message> = history().into_iter().take(4).collect();
    let mut manager = CompactionManager::new().with_budget(1_000);
    let outcome = run_text(&mut manager, provider(true, true), &messages, "auth");
    let CommandOutcome::Rejected { error } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(error.message_key, "command.session.compact.not_applicable");
    let detail = error.detail.as_ref().expect("reason detail");
    let reason = detail["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("Not enough messages to compact"),
        "{reason}"
    );
    assert_eq!(detail["budget"]["active_messages"], 4);
    assert!(!manager.is_compacting());
}

#[test]
fn held_lock_is_busy_and_mode_commands_round_trip() {
    let lock = tokio::sync::RwLock::new(CompactionManager::new());
    let guard = lock.try_read().unwrap();
    let invocation = with_trusted(|t| compact_invocation("s1", &CompactIntent::ModeStatus, t));
    let outcome =
        with_trusted(|t| execute_compact("s1", &lock, provider(true, true), &[], &invocation, t));
    assert!(matches!(outcome, CommandOutcome::Rejected { .. }));
    assert_eq!(key(&outcome), "command.session.compact.busy");
    assert_eq!(
        compact_notice(&key(&outcome)),
        "⚠ Cannot access compaction manager (lock held)"
    );
    drop(guard);

    let mut manager = CompactionManager::new();
    let outcome = run_text(&mut manager, provider(false, true), &[], "mode semantic");
    let CommandOutcome::Completed { data, .. } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(data["mode"], "semantic");
    assert_eq!(manager.mode(), CompactionMode::Semantic);
    let outcome = run_text(&mut manager, provider(false, true), &[], "mode");
    assert_eq!(key(&outcome), "command.session.compact.mode");
    assert_eq!(
        compact_notice(parse_compact_text("mode fast").unwrap_err()),
        "Usage: /compact mode <reactive|proactive|semantic>"
    );
}
