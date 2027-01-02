use super::super::prompt_response;
use super::*;
use UsagePricingStatus::{Metered, Partial, Unpriced};

fn snapshot(
    input: u64,
    output: u64,
    read: Option<u64>,
    write: Option<u64>,
    pricing: Option<UsagePricingStatus>,
) -> ServerEvent {
    ServerEvent::TokenUsage {
        input,
        output,
        response_only: false,
        cache_read_input: read,
        cache_creation_input: write,
        cache_write_ttls: None,
        prompt_tokens: None,
        effective_budget: None,
        pricing,
    }
}

#[test]
fn prompt_usage_deduplicates_live_snapshots_and_resets_per_call() {
    let mut usage = TurnUsage::default();
    for (input, output, read, write) in [
        (10, 2, 4, None),
        (10, 3, 4, Some(5)),
        (10, 3, 4, Some(5)),
        (8, 1, 2, Some(0)), // stale, not a reclassification
    ] {
        usage.observe_snapshot(
            &snapshot(input, output, Some(read), write, None),
            "anthropic",
        );
    }
    assert_eq!(
        usage.to_acp().unwrap(),
        json!({"inputTokens":19,"outputTokens":3,
        "totalTokens":22,"cachedReadTokens":4,"cachedWriteTokens":5})
    );
    usage.begin_call();
    usage.observe_snapshot(&snapshot(20, 3, Some(6), Some(7), None), "openrouter");
    assert_eq!(
        usage.to_acp().unwrap(),
        json!({"inputTokens":39,"outputTokens":6,
        "totalTokens":45,"cachedReadTokens":10,"cachedWriteTokens":12})
    );
}

#[test]
fn prompt_response_reports_usage_accumulated_across_the_turn() {
    let mut usage = TurnUsage::default();
    usage.observe_snapshot(
        &snapshot(10, 2, Some(4), Some(5), Some(Metered { nanos: 1 })),
        "claude",
    );
    usage.begin_call();
    usage.observe_snapshot(
        &snapshot(20, 3, Some(6), Some(7), Some(Unpriced)),
        "bedrock",
    );
    assert_eq!(
        prompt_response("end_turn", &usage),
        json!({"stopReason":"end_turn", "usage":{
            "totalTokens":57,"inputTokens":52,"outputTokens":5,"cachedReadTokens":10,"cachedWriteTokens":12
        }})
    );
}

#[test]
fn relay_snapshots_update_only_explicit_context_and_never_complete_the_turn() {
    for (provider, response_only) in [("anthropic", true), ("SeRvErLeSs", false)] {
        let mut usage = TurnUsage::new(AcpProfile::Extended);
        usage.observe_snapshot(
            &snapshot(100, 10, None, None, Some(Metered { nanos: 5 })),
            "openai",
        );
        for (input, output, read, prompt_tokens) in [
            (200, 20, Some(40), Some(200)),
            (200, 20, Some(40), None),
            (0, 0, None, Some(0)),
        ] {
            usage.begin_call();
            let event = ServerEvent::TokenUsage {
                input,
                output,
                response_only,
                prompt_tokens,
                cache_read_input: read,
                cache_creation_input: None,
                cache_write_ttls: None,
                effective_budget: None,
                pricing: Some(Metered { nanos: 0 }),
            };
            assert_eq!(usage.observe_snapshot(&event, provider), prompt_tokens);
            assert_eq!(
                prompt_response("end_turn", &usage),
                json!({"stopReason":"end_turn"})
            );
        }
        usage.begin_call();
        assert_eq!(
            usage.observe_snapshot(&snapshot(8, 1, None, None, None), "openai"),
            Some(8)
        );
        assert!(
            usage.to_acp().is_none(),
            "failover cannot recover relay totals"
        );
    }
}

#[test]
fn prompt_response_omits_unreported_usage_and_cache_fields() {
    let mut usage = TurnUsage::default();
    assert_eq!(
        prompt_response("end_turn", &usage),
        json!({"stopReason":"end_turn"})
    );
    usage.begin_call(); // setup before a retry without any answer
    usage.begin_call();
    usage.observe_snapshot(&snapshot(10, 2, None, None, None), "openai");
    assert_eq!(
        prompt_response("cancelled", &usage),
        json!({"stopReason":"cancelled",
        "usage":{"totalTokens":12,"inputTokens":10,"outputTokens":2}})
    );
    usage.begin_call();
    usage.message_end();
    assert!(usage.to_acp().is_none());
    usage.observe_snapshot(&snapshot(0, 0, Some(0), Some(0), Some(Unpriced)), "openai");
    assert_eq!(
        usage.to_acp().unwrap(),
        json!({"totalTokens":12,"inputTokens":10,"outputTokens":2})
    );
    usage.begin_call();
    usage.message_end();
    usage.begin_call();
    usage.observe_snapshot(&snapshot(10, 2, None, None, None), "openai");
    assert!(
        usage.to_acp().is_none(),
        "a later round cannot fill missing usage"
    );
}

#[test]
fn prompt_usage_replaces_cache_and_pricing_and_preserves_explicit_zero() {
    let mut usage = TurnUsage::new(AcpProfile::Extended);
    assert_eq!(
        usage.observe_snapshot(&snapshot(0, 2, None, None, Some(Partial)), "anthropic"),
        None
    );
    assert!(usage.to_acp().is_none());
    usage.observe_snapshot(&snapshot(10, 2, Some(5), Some(2), None), "anthropic");
    usage.message_end();
    for n in [12, 0, 0] {
        usage.observe_snapshot(
            &snapshot(10, 2, Some(3), None, Some(Metered { nanos: n })),
            "anthropic",
        );
    }
    assert_eq!(
        usage.to_acp().unwrap(),
        json!({"totalTokens":17,"inputTokens":15,"outputTokens":2,
        "cachedReadTokens":3,"cachedWriteTokens":2,"_meta":{"jcode":{"meteredCostNanos":"0"}}})
    );
    usage.begin_call();
    usage.observe_snapshot(
        &snapshot(8, 1, Some(0), None, Some(Metered { nanos: u64::MAX })),
        "openai",
    );
    let answer = usage.to_acp().unwrap();
    assert_eq!(
        answer["_meta"]["jcode"]["meteredCostNanos"],
        u64::MAX.to_string()
    );
    assert_eq!(answer["cachedReadTokens"], 3);
    assert!(answer.get("cachedWriteTokens").is_none());
    usage.begin_call();
    usage.observe_snapshot(
        &snapshot(0, 0, None, None, Some(Metered { nanos: 1 })),
        "openai",
    );
    assert!(usage.to_acp().unwrap().get("_meta").is_none());
}

#[test]
fn prompt_usage_rejects_incomplete_or_overflowed_turns_without_hiding_unpriced_tokens() {
    for (sample, provider) in [
        (snapshot(u64::MAX, 1, None, None, None), "openai"),
        (snapshot(u64::MAX, 0, Some(1), None, None), "anthropic"),
        (snapshot(99, 0, Some(100), None, None), "openai"),
        (snapshot(10, 0, None, None, Some(Partial)), "openai"),
    ] {
        let mut usage = TurnUsage::new(AcpProfile::Full);
        usage.observe_snapshot(&sample, provider);
        assert!(usage.to_acp().is_none());
        usage.begin_call();
        usage.observe_snapshot(&snapshot(8, 1, None, None, None), provider);
        assert!(usage.to_acp().is_none());
    }
    for price in [None, Some(Unpriced)] {
        let mut usage = TurnUsage::new(AcpProfile::Extended);
        usage.observe_snapshot(
            &snapshot(10, 0, None, None, Some(Metered { nanos: 4 })),
            "openai",
        );
        usage.begin_call();
        usage.observe_snapshot(&snapshot(2, 1, None, None, price), "openai");
        assert_eq!(
            usage.to_acp().unwrap(),
            json!({"inputTokens":12,"outputTokens":1,"totalTokens":13})
        );
    }
}

#[test]
fn message_end_settles_a_call_whose_counters_arrive_after_it() {
    // The daemon can emit MessageEnd before the last TokenUsage, so the
    // prompt loop must flag the boundary or a later begin_call drops the
    // settled totals from the response.
    let mut usage = TurnUsage::new(AcpProfile::Extended);
    usage.observe_snapshot(&snapshot(10, 2, None, None, None), "openai");
    usage.begin_call();
    usage.message_end();
    usage.observe_snapshot(&snapshot(0, 0, Some(0), Some(0), Some(Unpriced)), "openai");
    assert_eq!(
        usage.to_acp().unwrap(),
        json!({"totalTokens":12,"inputTokens":10,"outputTokens":2})
    );
}
