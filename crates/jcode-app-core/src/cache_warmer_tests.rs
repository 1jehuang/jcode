use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Mutex as AsyncMutex;

struct MockWarmProvider {
    calls: AtomicUsize,
    outcome: AsyncMutex<PromptCacheWarmOutcome>,
}

impl MockWarmProvider {
    fn new(outcome: PromptCacheWarmOutcome) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            outcome: AsyncMutex::new(outcome),
        }
    }
}

#[async_trait::async_trait]
impl Provider for MockWarmProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        unreachable!()
    }
    async fn warm_prompt_cache(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: &str,
    ) -> PromptCacheWarmOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome.lock().await.clone()
    }
    fn name(&self) -> &str {
        "claude"
    }
    fn model(&self) -> String {
        "claude-opus-5-5".to_string()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        unreachable!()
    }
}

fn make_snapshot(cached_tokens: u64, phase: WarmPhase, is_child_worker: bool) -> WarmSnapshot {
    WarmSnapshot {
        session_id: "test-session".into(),
        provider: Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Unsupported(
            "unused",
        ))),
        provider_name: "claude".into(),
        model: "claude-opus-5-5".into(),
        service_tier: None,
        account_label: Some("claude-fox".into()),
        is_child_worker,
        messages: vec![Message::user("hi")],
        tools: vec![],
        system_static: "sys".into(),
        system_dynamic: String::new(),
        ttl: Duration::from_secs(3600),
        cached_tokens,
        last_activity_at: Instant::now(),
        phase,
    }
}

#[test]
fn delay_uses_ninety_percent_with_ten_second_floor() {
    assert_eq!(
        warm_delay_for_ttl(Duration::from_secs(3600)),
        Some(Duration::from_secs(3240))
    );
    assert_eq!(
        warm_delay_for_ttl(Duration::from_secs(300)),
        Some(Duration::from_secs(270))
    );
    assert_eq!(
        warm_delay_for_ttl(Duration::from_secs(20)),
        Some(Duration::from_secs(10))
    );
    assert_eq!(warm_delay_for_ttl(Duration::from_secs(10)), None);
}

#[test]
fn quiet_hours_handles_normal_and_overnight_windows() {
    assert_eq!(parse_quiet_hours("01:30-08:00"), Some((90, 480)));
    assert!(minute_in_quiet_hours(120, 90, 480));
    assert!(!minute_in_quiet_hours(480, 90, 480));

    assert_eq!(parse_quiet_hours("23:00-07:00"), Some((1380, 420)));
    assert!(minute_in_quiet_hours(1400, 1380, 420));
    assert!(minute_in_quiet_hours(60, 1380, 420));
    assert!(!minute_in_quiet_hours(720, 1380, 420));
}

#[test]
fn policy_enforces_min_tokens_worker_cap_quiet_hours_and_ski_rental() {
    let policy = WarmPolicyConfig {
        mode: AnthropicCacheWarmingMode::Idle,
        idle_max_age: Duration::from_secs(240 * 60),
        min_tokens: 40_000,
        min_savings_usd: 0.05,
        quiet_hours: Some("01:30-08:00".into()),
    };
    let now = Instant::now();

    // 1. Small prompt rejected
    let small = make_snapshot(20_000, WarmPhase::Idle, false);
    assert!(matches!(
        evaluate_warm_decision(&small, &policy, 0.0, Some(now), now, false),
        WarmDecision::Stop(_)
    ));

    // 2. Large Opus 5.5 prompt (200k): avoided=$1.56, warm=$0.04, expected idle savings=$0.35 > $0.05
    let large = make_snapshot(200_000, WarmPhase::Idle, false);
    assert_eq!(
        evaluate_warm_decision(&large, &policy, 0.0, Some(now), now, false),
        WarmDecision::Proceed
    );

    // 3. Quiet hours blocks idle warming, but allows streaming tool waits
    assert!(matches!(
        evaluate_warm_decision(&large, &policy, 0.0, Some(now), now, true),
        WarmDecision::Stop(_)
    ));
    let large_streaming = make_snapshot(200_000, WarmPhase::Streaming, false);
    assert_eq!(
        evaluate_warm_decision(&large_streaming, &policy, 0.0, None, now, true),
        WarmDecision::Proceed
    );

    // 4. Child workers warm while streaming, stop immediately on idle
    let worker_stream = make_snapshot(200_000, WarmPhase::Streaming, true);
    assert_eq!(
        evaluate_warm_decision(&worker_stream, &policy, 0.0, None, now, false),
        WarmDecision::Proceed
    );
    let worker_idle = make_snapshot(200_000, WarmPhase::Idle, true);
    assert!(matches!(
        evaluate_warm_decision(&worker_idle, &policy, 0.0, Some(now), now, false),
        WarmDecision::Stop(_)
    ));

    // 5. Ski-rental cap stops once cumulative spend approaches avoided cold-write cost
    assert!(matches!(
        evaluate_warm_decision(&large, &policy, 1.53, Some(now), now, false),
        WarmDecision::Stop(_)
    ));
}

#[tokio::test]
async fn unexpected_cache_write_stops_warmer_immediately() {
    let provider = Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Warmed(
        jcode_provider_core::PromptCacheWarmUsage {
            model: "claude-opus-5-5".into(),
            input_tokens: 2,
            output_tokens: 0,
            cache_read_input_tokens: 18_000,
            cache_creation_input_tokens: 212_000,
            cache_creation_5m_tokens: None,
            cache_creation_1h_tokens: Some(212_000),
            service_tier: None,
            account_label: Some("claude-fox".into()),
        },
    )));
    let sid = format!("test-evict-{}", uuid::Uuid::new_v4());
    let mut snap = make_snapshot(250_000, WarmPhase::Streaming, false);
    snap.session_id = sid.clone();
    snap.provider = provider.clone();
    // Use a tiny TTL just above 10s margin so the timer fires quickly in test (1s).
    snap.ttl = Duration::from_secs(11);

    record_request_completed(snap);
    tokio::time::sleep(Duration::from_millis(1200)).await;

    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let status = session_status(&sid).expect("status present");
    assert!(!status.active);
    assert_eq!(status.last_outcome, "miss");
    assert!(status.stop_reason.unwrap_or_default().contains("eviction"));
    remove_session(&sid);
}

#[tokio::test]
async fn successful_warm_extends_ttl_reschedules_and_broadcasts_kv_cache_warmed() {
    let provider = Arc::new(MockWarmProvider::new(PromptCacheWarmOutcome::Warmed(
        jcode_provider_core::PromptCacheWarmUsage {
            model: "claude-opus-5-5".into(),
            input_tokens: 2,
            output_tokens: 0,
            cache_read_input_tokens: 200_000,
            cache_creation_input_tokens: 0,
            cache_creation_5m_tokens: Some(0),
            cache_creation_1h_tokens: Some(0),
            service_tier: None,
            account_label: Some("claude-fox".into()),
        },
    )));
    let sid = format!("test-warm-ok-{}", uuid::Uuid::new_v4());
    let events = Arc::new(StdMutex::new(Vec::<(String, u64, ServerEvent)>::new()));
    let events_cb = Arc::clone(&events);
    install_broadcast_callback(Arc::new(move |session_id, cache_read, event| {
        events_cb
            .lock()
            .unwrap()
            .push((session_id, cache_read, event));
    }));

    let mut snap = make_snapshot(200_000, WarmPhase::Streaming, false);
    snap.session_id = sid.clone();
    snap.provider = provider.clone();
    snap.ttl = Duration::from_secs(11); // fires in 1s

    record_request_completed(snap);
    assert!(has_active_warmers());
    transition_to_idle(&sid);
    tokio::time::sleep(Duration::from_millis(1250)).await;

    assert!(provider.calls.load(Ordering::SeqCst) >= 1);
    let status = session_status(&sid).expect("status present");
    assert!(status.active, "warmer should stay armed after a clean warm");
    assert!(status.warm_count >= 1);
    assert_eq!(status.last_outcome, "hit");
    assert!(status.total_warm_cost_usd > 0.0);

    let captured = events.lock().unwrap();
    let matched = captured.iter().find(|(s, _, _)| s == &sid);
    assert!(matched.is_some(), "expected KvCacheWarmed broadcast");
    if let Some((
        _,
        read_tok,
        ServerEvent::KvCacheWarmed {
            cache_read_tokens,
            cache_creation_tokens,
            ttl_secs,
            warm_count,
            phase,
            ..
        },
    )) = matched
    {
        assert_eq!(*read_tok, 200_000);
        assert_eq!(*cache_read_tokens, 200_000);
        assert_eq!(*cache_creation_tokens, 0);
        assert_eq!(*ttl_secs, 11);
        assert_eq!(*warm_count, 1);
        assert_eq!(phase, "idle");
    } else {
        panic!("unexpected broadcast event variant");
    }

    // Foreground pause cancels scheduled warm immediately while preserving last_outcome
    pause_for_foreground_request(&sid);
    let paused = session_status(&sid).expect("paused status present");
    assert!(!paused.active);
    assert!(paused.next_warm_in_secs.is_none());
    assert_eq!(paused.last_outcome, "hit");

    // Deferred KV refresh is preserved until consumed by the next foreground request.
    let pending_refresh = take_pending_warm_refresh(&sid);
    assert!(pending_refresh.is_some());
    assert_eq!(pending_refresh.unwrap().1, 200_000);
    assert!(take_pending_warm_refresh(&sid).is_none());

    // Recording a subsequent foreground turn preserves session-wide warm_count and total cost.
    let prev_count = paused.warm_count;
    let prev_cost = paused.total_warm_cost_usd;
    let mut next_snap = make_snapshot(210_000, WarmPhase::Streaming, false);
    next_snap.session_id = sid.clone();
    next_snap.provider = provider.clone();
    next_snap.ttl = Duration::from_secs(3600);
    record_request_completed(next_snap);
    let after_turn = session_status(&sid).expect("status after next turn");
    assert_eq!(after_turn.warm_count, prev_count);
    assert!((after_turn.total_warm_cost_usd - prev_cost).abs() < 1e-9);

    remove_session(&sid);
    assert!(session_status(&sid).is_none());
}

#[test]
fn five_minute_ttl_leaves_enough_remaining_window_for_transient_retry() {
    let ttl_5m = Duration::from_secs(300);
    let delay = warm_delay_for_ttl(ttl_5m).expect("5m TTL must schedule warm");
    let remaining = ttl_5m.saturating_sub(delay);
    assert!(
        remaining >= TRANSIENT_RETRY_MIN_REMAINING,
        "5m TTL warm at {}s leaves {}s remaining, must be >= {}s for transient retries",
        delay.as_secs(),
        remaining.as_secs(),
        TRANSIENT_RETRY_MIN_REMAINING.as_secs()
    );
}
