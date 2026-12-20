use super::LiveCoverageRecordedSpend;
use crate::live_tests::{
    LiveVerificationAuth, LiveVerificationEvent, LiveVerificationPaths, LiveVerificationResult,
    LiveVerificationStage, append_event_to_paths, checkpoints,
    format_provider_test_coverage_report, format_strict_live_provider_model_coverage_summary,
    load_coverage, summarize_coverage_snapshot,
};
use chrono::Duration;
use serde_json::{Value, json};

fn partial_run() -> Value {
    json!({
        "billable_calls": 3,
        "prompt_tokens": 20, "completion_tokens": 7, "total_tokens": 27,
        "cache_read_input_tokens": 6, "cache_creation_input_tokens": 1,
        "has_token_data": true, "complete_token_calls": 2,
        "reported_cost_usd": 0.125, "reported_cost_calls": 1,
        "metered_cost_nanos": 2_000_000, "metered_calls": 2, "unpriced_calls": 1
    })
}

fn render(spend: &LiveCoverageRecordedSpend) -> String {
    let mut output = String::new();
    spend.append_report(&mut output);
    output
}

#[test]
fn ledger_preserves_run_spend_and_reports_deduplicated_matching_entries() {
    let dir = tempfile::tempdir().unwrap();
    let paths = LiveVerificationPaths {
        events: dir.path().join("events.jsonl"),
        coverage: dir.path().join("coverage.json"),
    };
    let chat = checkpoints::NON_STREAMING_CHAT_COMPLETION;
    let event = LiveVerificationEvent::new(
        "provider_doctor_strict_e2e",
        "fixture",
        "Fixture",
        LiveVerificationAuth::non_secret("fixture", None::<&str>),
        LiveVerificationResult::Passed,
    )
    .with_model("model-a");
    let mut spend = partial_run();
    spend["future_field"] = json!(42);
    let paid = event
        .clone()
        .with_capabilities([chat])
        .with_stage(LiveVerificationStage::passed(chat).with_evidence("spend", spend.clone()))
        .with_metadata("spend", spend.clone());
    append_event_to_paths(&paid, &paths).unwrap();

    // The same checkpoint signature under an older coverage key must not
    // double count. A later offline verdict must not hide paid work either.
    let mut old = paid.clone().with_capabilities(["old"]);
    old.recorded_at -= Duration::minutes(1);
    append_event_to_paths(&old, &paths).unwrap();
    let mut offline = event
        .with_stage(LiveVerificationStage::skipped(chat, "offline"))
        .with_metadata("spend", json!({"billable_calls": 0}));
    offline.recorded_at += Duration::minutes(1);
    append_event_to_paths(&offline, &paths).unwrap();
    append_event_to_paths(&paid.clone().with_model("model-b"), &paths).unwrap();

    let (coverage, _) = load_coverage(Some(&paths.coverage)).unwrap();
    assert_eq!(
        coverage.latest[&paid.coverage_key()].spend.as_ref(),
        Some(&spend)
    );
    let summary = summarize_coverage_snapshot(&coverage, "fixture");
    assert_eq!(
        serde_json::to_value(&summary).unwrap()["recorded_spend"],
        json!({
            "runs_with_spend": 3, "billable_calls": 6, "calls_with_coverage_counts": 6,
            "prompt_tokens": 40, "completion_tokens": 14, "total_tokens": 54,
            "cache_read_input_tokens": 12, "cache_creation_input_tokens": 2,
            "has_token_data": true, "complete_token_calls": 4,
            "reported_cost_usd": 0.25, "reported_cost_calls": 2,
            "metered_cost_nanos": 4_000_000, "metered_calls": 4, "unpriced_calls": 2,
        })
    );
    let strict = format_strict_live_provider_model_coverage_summary(&summary, 1);
    assert!(strict.contains("54 tokens (40 in, 14 out) (partial: 4/6 calls complete)"));
    assert!(strict.contains("provider-reported cost: $0.250000 (partial: 2/6 calls)"));
    assert!(strict.contains("local API-key estimate: $0.004000000 (partial: 2/6 calls priced)"));
    assert!(strict.contains("2 unpriced API-key call(s)"));
    assert!(strict.contains("Do not add them"));
    assert!(!strict.contains("$0.254"));

    let detail = format_provider_test_coverage_report("fixture", "model-a", Some(&paths.coverage));
    assert!(detail.contains("27 tokens (20 in, 7 out) (partial: 2/3 calls complete)"));
    assert!(detail.contains("cache included in input: 6 read, 1 written"));
    assert!(detail.contains("provider-reported cost: $0.125000 (partial: 1/3 calls)"));
    assert!(detail.contains("local API-key estimate: $0.002000000 (partial: 1/3 calls priced)"));
    assert!(!detail.contains("$0.250000"));
}

#[test]
fn absence_zero_calls_and_unpriced_calls_are_not_zero_usage_or_cost() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&Value::Null);
    spend.accumulate(&json!({}));
    assert!(spend.is_empty());
    assert!(render(&spend).is_empty());

    spend.accumulate(&json!({"billable_calls": 0}));
    let offline = render(&spend);
    assert!(offline.contains("no billable API calls observed"));
    assert!(!offline.contains("tokens"));
    assert!(!offline.contains('$'));

    spend.accumulate(&json!({
        "billable_calls": 1,
        "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0,
        "has_token_data": false, "complete_token_calls": 0,
        "reported_cost_usd": null, "reported_cost_calls": 0,
        "metered_cost_nanos": null, "metered_calls": 1, "unpriced_calls": 1,
    }));
    let encoded = serde_json::to_value(&spend).unwrap();
    assert_eq!(encoded["has_token_data"], false);
    assert_eq!(encoded["reported_cost_usd"], Value::Null);
    assert_eq!(encoded["metered_cost_nanos"], Value::Null);
    let text = render(&spend);
    assert!(text.contains("token usage: not reported"));
    assert!(text.contains("provider-reported cost: not reported"));
    assert!(text.contains("local API-key estimate: unavailable"));
    assert!(text.contains("1 unpriced API-key call"));
    assert!(!text.contains('$'));
    assert!(!text.contains("0 tokens"));
}

#[test]
fn explicit_zero_is_known_and_missing_calls_make_each_subtotal_partial() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&json!({
        "billable_calls": 1,
        "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0,
        "has_token_data": true, "complete_token_calls": 1,
        "reported_cost_usd": 0.0, "reported_cost_calls": 1,
        "metered_cost_nanos": 0, "metered_calls": 1, "unpriced_calls": 0,
    }));
    assert!(spend.has_token_data);
    assert_eq!(spend.reported_cost_usd, Some(0.0));
    assert_eq!(spend.metered_cost_nanos, Some(0));
    let complete = render(&spend);
    assert!(complete.contains("0 tokens (0 in, 0 out)"));
    assert!(complete.contains("provider-reported cost: $0.000000"));
    assert!(complete.contains("local API-key estimate: $0.000000000"));
    assert!(!complete.contains("partial"));
    spend.accumulate(&json!({
        "billable_calls": 1, "has_token_data": false, "complete_token_calls": 0,
        "reported_cost_calls": 0, "metered_calls": 0, "unpriced_calls": 0,
    }));
    let partial = render(&spend);
    assert_eq!(partial.matches("partial: 1/2").count(), 3);
    assert_eq!(
        spend.unpriced_calls, 0,
        "unmetered calls aren't unpriced API-key calls"
    );
}

#[test]
fn total_only_usage_and_sub_microdollar_cost_do_not_invent_zeroes() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&json!({
        "billable_calls": 1, "total_tokens": 17,
        "has_token_data": true, "complete_token_calls": 0,
        "reported_cost_usd": 0.000000001, "reported_cost_calls": 1,
    }));
    let report = render(&spend);
    assert!(report.contains("17 tokens (partial: 0/1 calls complete)"));
    assert!(!report.contains("0 in"));
    assert!(report.contains("provider-reported cost: $0.000000001"));
    assert_eq!(spend.metered_cost_nanos, None);
}

#[test]
fn older_run_subtotals_survive_without_implying_known_per_call_coverage() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&json!({
        "billable_calls": 2, "prompt_tokens": 7, "completion_tokens": 0,
        "total_tokens": 0, "has_token_data": true, "reported_cost_usd": 0.25,
    }));
    spend.accumulate(&partial_run());
    assert_eq!(spend.billable_calls, 5);
    assert_eq!(spend.calls_with_coverage_counts, 3);
    assert_eq!(spend.total_tokens, 34);
    assert_eq!(spend.complete_token_calls, 2);
    assert_eq!(spend.reported_cost_usd, Some(0.375));
    assert_eq!(spend.reported_cost_calls, 1);
    assert_eq!(spend.metered_cost_nanos, Some(2_000_000));
    let text = render(&spend);
    assert!(text.contains("coverage unknown for 2 legacy calls"));
    assert!(!text.contains("1/5 calls"));
    let old_summary: LiveCoverageRecordedSpend = serde_json::from_value(json!({
        "runs_with_spend": 1, "billable_calls": 1, "prompt_tokens": 1,
        "completion_tokens": 1, "total_tokens": 2, "reported_cost_usd": null
    }))
    .unwrap();
    assert_eq!(old_summary.total_tokens, 2);
    assert_eq!(old_summary.metered_cost_nanos, None);
    assert!(render(&old_summary).contains("coverage unknown for 1 legacy call"));
}

#[test]
fn an_api_key_estimate_never_becomes_a_provider_reported_cost() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&json!({
        "billable_calls": 1, "has_token_data": false, "complete_token_calls": 0,
        "reported_cost_usd": null, "reported_cost_calls": 0,
        "metered_cost_nanos": 1, "metered_calls": 1, "unpriced_calls": 0,
    }));
    assert_eq!(spend.reported_cost_usd, None);
    let text = render(&spend);
    assert!(text.contains("provider-reported cost: not reported"));
    assert!(text.contains("local API-key estimate: $0.000000001"));
    assert_eq!(text.matches('$').count(), 1);
}

#[test]
fn invalid_or_overflowing_data_cannot_claim_coverage_or_erase_known_subtotals() {
    let mut spend = LiveCoverageRecordedSpend::default();
    spend.accumulate(&partial_run());
    spend.accumulate(&json!({
        "billable_calls": 1, "complete_token_calls": 1, "has_token_data": true,
        "prompt_tokens": u64::MAX, "completion_tokens": 0, "total_tokens": u64::MAX,
        "reported_cost_usd": -1.0, "reported_cost_calls": 1,
        "metered_cost_nanos": u64::MAX, "metered_calls": 1, "unpriced_calls": 0,
    }));
    assert_eq!(spend.complete_token_calls, 2);
    assert_eq!(spend.total_tokens, u64::MAX);
    assert_eq!(spend.reported_cost_usd, Some(0.125));
    assert_eq!(spend.reported_cost_calls, 1);
    assert_eq!(spend.metered_cost_nanos, Some(2_000_000));
    assert_eq!(spend.metered_calls, 3);
    assert_eq!(spend.unpriced_calls, 2);
}
