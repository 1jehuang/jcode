use super::*;

#[tokio::test]
async fn cancellation_is_scoped_by_tenant_session_and_turn() {
    let registry = Arc::new(TurnCancellations::default());
    let mut first = registry.register("a", "s", "one").unwrap();
    let other = registry.register("b", "s", "one").unwrap();
    let mut working = registry.working_sessions();
    working.sort();
    assert_eq!(
        working,
        [("a".into(), "s".into()), ("b".into(), "s".into())]
    );
    registry.cancel("a", "s", "one").unwrap();
    first.signal.wait_for(|cancelled| *cancelled).await.unwrap();
    assert!(!*other.signal.borrow());
    drop(first);
    assert_eq!(registry.working_sessions(), [("b".into(), "s".into())]);
    let next = registry.register("a", "s", "two").unwrap();
    registry.cancel("a", "s", "one").unwrap();
    assert!(
        !*next.signal.borrow(),
        "late Stop must not cancel the next turn"
    );
}

#[tokio::test]
async fn interleaves_reach_only_the_running_turn_and_stay_private() {
    let registry = Arc::new(TurnCancellations::default());
    let request = |text: &str| InterleaveRequest {
        content: text.into(),
        display_role: Some("jarvis_user".into()),
        images: Vec::new(),
        client_id: Some("c1".into()),
    };
    assert!(!registry.interleave("a", "s", "t", request("early")));
    let active = registry.register("a", "s", "t").unwrap();
    assert!(registry.interleave("a", "s", "t", request("hi")));
    assert!(!registry.interleave("b", "s", "t", request("other tenant")));
    let json = serde_json::to_string(&registry.progress("a", "s", "t").unwrap()).unwrap();
    assert!(
        !json.contains("hi"),
        "inbox must not leak into progress: {json}"
    );
    let taken = with_live_progress(Arc::clone(&active.progress), async {
        let take = live_interleave_taker().unwrap();
        (take(), take())
    })
    .await;
    assert_eq!(taken.0, vec![request("hi")]);
    assert!(taken.1.is_empty());
    drop(active);
    assert!(!registry.interleave("a", "s", "t", request("late")));
}

#[tokio::test]
async fn execution_machine_is_private_to_the_submitting_turn_and_clears_on_disconnect() {
    let registry = Arc::new(TurnCancellations::default());
    let active = registry.register("a", "s", "t").unwrap();
    let _other = registry.register("b", "s", "t").unwrap();
    let report = with_live_progress(Arc::clone(&active.progress), async {
        live_execution_reporter().unwrap()
    })
    .await;
    for invalid in ["/private/dir", "user@example.org", "bad\nname"] {
        report(Some(invalid.into()));
    }
    let snapshot = || registry.progress("a", "s", "t").unwrap();
    assert_eq!(snapshot(), LiveTurnProgress::default());
    report(Some("laptop".into()));
    report(Some("laptop".into()));
    report(Some("jcode-cloud".into()));
    assert_eq!(snapshot().execution_machine.as_deref(), Some("jcode-cloud"));
    assert_eq!(snapshot().seq, 2);
    assert!(!snapshot().observed_work());
    assert!(
        registry
            .progress("b", "s", "t")
            .unwrap()
            .execution_machine
            .is_none()
    );
    assert!(
        registry
            .admin_progress("a", "s")
            .unwrap()
            .execution_machine
            .is_none()
    );
    report(None);
    assert_eq!(snapshot().execution_machine.as_deref(), Some(""));
    drop(active);
    let _next = registry.register("a", "s", "t2").unwrap();
    report(Some("stale".into()));
    assert!(
        registry
            .progress("a", "s", "t2")
            .unwrap()
            .execution_machine
            .is_none()
    );
}

#[tokio::test]
async fn video_preview_is_optional_not_replay_or_assistant_progress() {
    let p = Arc::new(LiveProgress::default());
    let old = serde_json::to_value(&*p.snapshot()).unwrap();
    assert!(old.get("silent_video_preview").is_none());
    assert!(old.get("video_preview_omitted").is_none());
    let legacy = serde_json::from_value::<LiveTurnProgress>(old).unwrap();
    assert!(!legacy.silent_video_preview && !legacy.video_preview_omitted);
    with_live_progress(p.clone(), async {
        let report = live_video_preview_reporter().unwrap();
        report(true);
        report(true);
        {
            let snapshot = p.snapshot();
            assert_eq!(snapshot.seq, 1);
            assert!(snapshot.video_preview_omitted && !snapshot.silent_video_preview);
            assert!(!snapshot.observed_work());
            assert!(snapshot.text.is_empty() && snapshot.events.is_empty());
        }
        report(false);
        report(false);
    })
    .await;
    let p = p.snapshot();
    for cursor in [None, Some((0, 0))] {
        let (snapshot, suffix) = p.result_snapshot(cursor);
        assert_eq!(suffix, cursor.is_some());
        let wire = serde_json::to_value(snapshot).unwrap();
        let display: LiveTurnProgress = serde_json::from_value(wire).unwrap();
        assert!(display.silent_video_preview && display.video_preview_omitted);
        assert_eq!(display.seq, 2);
        assert!(!display.observed_work());
        assert!(display.text.is_empty() && display.events.is_empty());
    }
}

#[tokio::test]
async fn retry_events_require_negotiation_and_are_not_tool_progress() {
    for enabled in [false, true] {
        let p = Arc::new(LiveProgress::default());
        p.snapshot().recovery_events = enabled;
        with_live_progress(p.clone(), async {
            let report = live_event_reporter().unwrap();
            report(LiveTurnEvent::Retrying {
                attempt: 2,
                max: 3,
                delay_ms: 1250,
            });
            report(LiveTurnEvent::RetryRollback { attempt: 2, max: 3 });
            assert!(!p.snapshot().observed_work());
            report(LiveTurnEvent::Text {
                text: "done".into(),
            });
        })
        .await;
        let p = p.snapshot();
        assert_eq!(p.events.len(), if enabled { 3 } else { 1 });
        assert_eq!(p.seq as usize, p.events.len());
        assert!(p.observed_work());
    }
}

#[tokio::test]
async fn renewal_is_once_for_the_submitting_account_and_only_on_a_live_stream() {
    let root = Arc::new(LiveProgress::default());
    let sync = with_live_progress(root.clone(), async { LiveVaultSync::capture() }).await;
    assert!(!sync.request_renewal("claude:a"));
    root.renewal_account.set("claude:a".into()).unwrap();
    assert!(!sync.request_renewal("claude:b"));
    assert!(!sync.request_renewal("openai:a"));
    root.snapshot().delivery_lost = true;
    assert!(!sync.request_renewal("claude:a"));
    assert!(!root.snapshot().observed_work());
    root.snapshot().delivery_lost = false;
    assert!(sync.request_renewal("claude:a"));
    assert!(!sync.clone().request_renewal("claude:a"));
    let p = root.snapshot();
    assert!(p.committed && p.vault_sync_requested);
    assert_eq!(p.seq, 1);
    let encoded = serde_json::to_string(&*p).unwrap();
    assert!(!encoded.contains("claude:a") && !encoded.contains("vault_sync_requested"));
}

#[tokio::test]
async fn detached_worker_can_only_signal_its_original_live_turn() {
    let root = Arc::new(LiveProgress::default());
    let other = Arc::new(LiveProgress::default());
    let signal = with_live_progress(root.clone(), async { LiveVaultSync::capture() }).await;
    assert!(!signal.request());
    let worker = signal.clone();
    tokio::spawn(with_live_progress(other.clone(), async move {
        worker.worker_dispatched();
        assert!(worker.request());
        assert!(worker.request());
    }))
    .await
    .unwrap();
    let p = root.snapshot().clone();
    assert!(p.observed_work() && p.vault_sync_requested);
    assert_eq!(p.seq, 2);
    assert!(
        serde_json::to_value(p)
            .unwrap()
            .get("vault_sync_requested")
            .is_none()
    );
    assert_eq!(*other.snapshot(), LiveTurnProgress::default());
    drop(root);
    assert!(!signal.request());
}

#[tokio::test]
async fn live_progress_is_reported_per_turn_and_cleared_on_finish() {
    let registry = Arc::new(TurnCancellations::default());
    let active = registry.register("a", "s", "t").unwrap();
    report_live_usage(Some(1), Some(1)); // outside a turn: no-op
    assert_eq!(registry.progress("a", "s", "t").unwrap().seq, 0);
    with_live_progress(Arc::clone(&active.progress), async {
        report_live_usage(Some(1200), Some(40));
        report_live_usage(Some(1200), Some(40));
    })
    .await;
    let snapshot = registry.progress("a", "s", "t").unwrap();
    assert_eq!(
        (snapshot.input_tokens, snapshot.output_tokens, snapshot.seq),
        (Some(1200), Some(40), 1)
    );
    assert_eq!(registry.admin_progress("a", "s"), Some(snapshot));
    assert!(registry.admin_progress("b", "s").is_none());
    assert!(registry.admin_progress("a", "other").is_none());
    assert!(registry.progress("b", "s", "t").is_none());
    drop(active);
    assert!(registry.progress("a", "s", "t").is_none());
}

#[tokio::test(start_paused = true)]
async fn inbox_wakes_only_its_turn_and_retains_messages_before_subscription() {
    let registry = Arc::new(TurnCancellations::default());
    let active = registry.register("a", "s", "t").unwrap();
    let _other = registry.register("b", "s", "t").unwrap();
    let message = |text: &str| InterleaveRequest {
        content: text.into(),
        display_role: None,
        images: vec![],
        client_id: None,
    };
    for text in ["first", "second"] {
        assert!(registry.interleave("a", "s", "t", message(text)));
    }
    let mut inbox = with_live_progress(active.progress.clone(), async {
        live_interleave_receiver().unwrap()
    })
    .await;
    assert_eq!(
        tokio::time::timeout(Duration::ZERO, inbox.recv())
            .await
            .unwrap(),
        [message("first"), message("second")]
    );
    assert!(registry.interleave("b", "s", "t", message("other")));
    assert!(
        tokio::time::timeout(Duration::from_secs(60), inbox.recv())
            .await
            .is_err()
    );
    assert!(registry.interleave("a", "s", "t", message("third")));
    assert_eq!(
        tokio::time::timeout(Duration::ZERO, inbox.recv())
            .await
            .unwrap(),
        [message("third")]
    );
    assert_eq!(active.progress.snapshot().seq, 0);
}

#[tokio::test(start_paused = true)]
async fn superseding_register_cancels_stale_turn_and_takes_over() {
    let registry = Arc::new(TurnCancellations::default());
    let mut stale = registry.register("a", "s", "old").unwrap();
    assert!(registry.register("a", "s", "new").is_err());
    let unwind = tokio::spawn(async move {
        stale.signal.wait_for(|cancelled| *cancelled).await.unwrap();
        drop(stale);
    });
    let start = tokio::time::Instant::now();
    let next = registry
        .register_superseding("a", "s", "new", "old")
        .await
        .unwrap();
    unwind.await.unwrap();
    assert!(!*next.signal.borrow());
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(
        registry
            .register_superseding("a", "s", "later", "old")
            .await
            .is_err()
    );
    assert!(!*next.signal.borrow());
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(
        registry
            .register_superseding("a", "s", "later", "new")
            .await
            .is_err()
    );
    assert_eq!(start.elapsed(), Duration::from_secs(15));
}

#[test]
fn pending_cancel_budget_is_tenant_scoped_and_never_blocks_active_stop() {
    let registry = Arc::new(TurnCancellations::default());
    let active = registry.register("full", "active", "live").unwrap();
    for index in 0..256 {
        registry
            .cancel("full", "pending", &index.to_string())
            .unwrap();
    }
    assert!(registry.cancel("full", "pending", "overflow").is_err());
    registry.cancel("other", "pending", "new").unwrap();
    registry.cancel("full", "active", "live").unwrap();
    assert!(*active.signal.borrow());
}

#[test]
fn precancel_is_retained_and_disconnect_is_not_cancellation() {
    let registry = Arc::new(TurnCancellations::default());
    registry.cancel("a", "s", "before-post").unwrap();
    let precancelled = registry.register("a", "s", "before-post").unwrap();
    assert!(*precancelled.signal.borrow());
    drop(precancelled);
    let disconnected = registry.register("a", "s", "disconnect").unwrap();
    assert!(!*disconnected.signal.borrow());
    assert!(registry.register("a", "s", "concurrent").is_err());
    drop(disconnected);
    let next = registry.register("a", "s", "concurrent").unwrap();
    assert!(!*next.signal.borrow());
}
