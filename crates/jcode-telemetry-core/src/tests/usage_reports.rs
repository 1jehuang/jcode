use super::*;

#[test]
fn usage_report_rejections_do_not_trip_the_process_breaker() {
    assert!(payload_is_breaker_exempt(
        &serde_json::json!({"event": "usage_report"})
    ));
    assert!(!payload_is_breaker_exempt(
        &serde_json::json!({"event": "session_end"})
    ));
    assert!(!payload_is_breaker_exempt(&serde_json::json!({})));
}

#[test]
fn usage_report_is_attributed_to_caller_session_not_global_slot() {
    let _guard = lock_telemetry_test_state();
    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
    // The global slot belongs to a different (most recently created) agent,
    // as happens when a swarm worker is constructed in a shared server.
    begin_session_with_mode("claude", "claude-opus-5", None, false);
    let global_session = SESSION_STATE
        .lock()
        .unwrap()
        .as_ref()
        .map(|state| state.session_id.clone())
        .unwrap();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();

    record_provider_usage(
        Some("agent-session-a"),
        "OpenAI",
        "gpt-6-astra",
        UsageSource::Agent,
        ProviderUsage {
            input_tokens: 1_000,
            output_tokens: 200,
            cache_read_input_tokens: Some(800),
            cache_creation_input_tokens: None,
        },
    );

    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    let report = emitted
        .iter()
        .find(|payload| payload["event"] == "usage_report")
        .expect("usage_report emitted");
    assert_eq!(report["session_id"], "agent-session-a");
    assert_ne!(report["session_id"], global_session.as_str());
    assert_eq!(report["provider"], "OpenAI");
    assert_eq!(report["model"], "gpt-6-astra");
    assert_eq!(report["requested_model"], "gpt-6-astra");
    assert!(report.get("resolved_model").is_none());
    assert_eq!(report["source"], "agent");
    assert_eq!(report["input_tokens"], 200);
    assert_eq!(report["output_tokens"], 200);
    assert_eq!(report["cache_read_input_tokens"], 800);
    assert_eq!(report["cache_creation_input_tokens"], 0);
    assert_eq!(report["total_tokens"], 1_200);
    assert_eq!(report["usage_contract_version"], 2);
    assert!(chrono::DateTime::parse_from_rfc3339(report["occurred_at"].as_str().unwrap()).is_ok());
    assert_eq!(report["responses"], 1);
    assert!(report.get("build_channel").is_some());
    assert!(report.get("is_ci").is_some());
    // No content-bearing fields.
    for forbidden in ["prompt", "text", "content", "messages"] {
        assert!(
            report.get(forbidden).is_none(),
            "{forbidden} must not be sent"
        );
    }

    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
}

#[test]
fn usage_report_preserves_requested_alias_and_observed_resolution() {
    let _guard = lock_telemetry_test_state();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let oversized = "a".repeat(121);
    let oversized_unicode = "界".repeat(41);
    for resolved in [
        Some("vendor/future-model-2030"),
        None,
        Some(" \n "),
        Some(oversized.as_str()),
        Some(oversized_unicode.as_str()),
    ] {
        record_provider_usage_with_model_attribution(
            Some("attribution-session"),
            "OpenRouter",
            "high",
            resolved,
            UsageSource::Agent,
            ProviderUsage {
                input_tokens: 10,
                output_tokens: 2,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
        );
    }
    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap();
    let reports: Vec<_> = emitted
        .iter()
        .filter(|event| event["event"] == "usage_report")
        .collect();
    assert_eq!(reports.len(), 5);
    assert_eq!(reports[0]["model"], "vendor/future-model-2030");
    assert_eq!(reports[0]["requested_model"], "high");
    assert_eq!(reports[0]["resolved_model"], "vendor/future-model-2030");
    for report in &reports[1..] {
        assert_eq!(report["model"], "high");
        assert_eq!(report["requested_model"], "high");
        assert!(report.get("resolved_model").is_none());
    }
    // Old durable outbox payloads must still deserialize without metadata.
    let mut legacy = reports[0].clone();
    legacy.as_object_mut().unwrap().remove("requested_model");
    legacy.as_object_mut().unwrap().remove("resolved_model");
    // Wire types contain &'static str labels, so the test fixture must outlive
    // the decoded value just like their normal static event vocabulary.
    let legacy: &'static str = Box::leak(serde_json::to_string(&legacy).unwrap().into_boxed_str());
    let decoded: UsageReportEvent = serde_json::from_str(legacy).unwrap();
    assert!(decoded.requested_model.is_none());
    assert!(decoded.resolved_model.is_none());
}

#[test]
fn usage_report_falls_back_to_global_session_and_skips_zero_usage() {
    let _guard = lock_telemetry_test_state();
    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
    begin_session_with_mode("openai", "gpt-5.6-luna", None, false);
    let global_session = SESSION_STATE
        .lock()
        .unwrap()
        .as_ref()
        .map(|state| state.session_id.clone())
        .unwrap();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();

    record_provider_usage(
        None,
        "openai",
        "gpt-5.6-luna",
        UsageSource::Compaction,
        ProviderUsage::default(),
    );
    assert!(
        TEST_EMITTED_PAYLOADS
            .lock()
            .unwrap()
            .iter()
            .all(|payload| payload["event"] != "usage_report"),
        "zero usage must not emit"
    );

    record_simple_completion_usage(
        None,
        "openai",
        "gpt-5.6-luna",
        UsageSource::Compaction,
        jcode_provider_core::SimpleCompletionUsage {
            input_tokens: Some(3_000),
            output_tokens: Some(400),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
            ..Default::default()
        },
    );
    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    let report = emitted
        .iter()
        .find(|payload| payload["event"] == "usage_report")
        .expect("compaction usage_report emitted");
    assert_eq!(report["session_id"], global_session.as_str());
    assert_eq!(report["source"], "compaction");
    assert_eq!(report["total_tokens"], 3_400);

    if let Ok(mut session) = SESSION_STATE.lock() {
        *session = None;
    }
}

#[test]
fn simple_completion_usage_prefers_observed_request_metadata() {
    let _guard = lock_telemetry_test_state();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    for resolved_model in [Some("actual-model".to_string()), None] {
        record_simple_completion_usage(
            Some("side-call"),
            "openai",
            "fallback-model",
            UsageSource::Compaction,
            jcode_provider_core::SimpleCompletionUsage {
                requested_model: Some("private-alias".into()),
                resolved_model,
                input_tokens: Some(10),
                ..Default::default()
            },
        );
    }
    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap();
    assert_eq!(emitted.len(), 2);
    assert_eq!(emitted[0]["model"], "actual-model");
    assert_eq!(emitted[0]["requested_model"], "private-alias");
    assert_eq!(emitted[0]["resolved_model"], "actual-model");
    assert_eq!(emitted[1]["model"], "private-alias");
    assert_eq!(emitted[1]["requested_model"], "private-alias");
    assert!(emitted[1].get("resolved_model").is_none());
}

#[test]
fn simple_completion_retries_report_each_measured_attempt_once() {
    let _guard = lock_telemetry_test_state();
    for (provider, fresh_input, total) in [("openrouter", 30, 100), ("claude", 100, 170)] {
        let mut usage = jcode_provider_core::SimpleCompletionUsage {
            request_provider: Some(provider.into()),
            requested_model: Some("alias".into()),
            resolved_model: Some("first".into()),
            ..Default::default()
        };
        usage.observe_cumulative(Some(100), None, Some(60), Some(10));
        usage.rollback_attempt();
        usage.rollback_attempt(); // No measurements during setup.
        usage.observe_cumulative(Some(0), None, None, None);
        usage.rollback_attempt(); // All-zero reports are not spend.
        usage.observe_cumulative(Some(9), Some(4), None, None);
        let session = Some("retry-session");
        for failed in [false, true] {
            TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
            let mut usage = usage.clone();
            if failed {
                // Even a terminal failure before usage must keep both earlier attempts.
                usage.rollback_attempt();
                assert!(usage.is_empty());
                let error = anyhow::Error::new(jcode_provider_core::SimpleCompletionError::new(
                    anyhow::anyhow!("private error"),
                    usage,
                    provider.into(),
                    "alias".into(),
                ))
                .context("caller context");
                record_simple_completion_failure_usage(session, UsageSource::Sidecar, &error);
            } else {
                record_simple_completion_usage(
                    session,
                    "fallback",
                    "fallback-model",
                    UsageSource::Compaction,
                    usage,
                );
            }
            let reports = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
            assert_eq!(reports.len(), 2);
            assert_ne!(reports[0]["event_id"], reports[1]["event_id"]);
            let source = if failed { "sidecar" } else { "compaction" };
            for report in &reports {
                assert_eq!(report["provider"], provider);
                assert_eq!(report["session_id"], "retry-session");
                assert_eq!(report["source"], source);
                assert_eq!(report["requested_model"], "alias");
                assert_eq!(report["responses"], 1);
            }
            assert_eq!(reports[0]["resolved_model"], "first");
            assert_eq!(reports[0]["input_tokens"], fresh_input);
            assert_eq!(reports[0]["cache_read_input_tokens"], 60);
            assert_eq!(reports[0]["cache_creation_input_tokens"], 10);
            assert_eq!(reports[0]["total_tokens"], total);
            assert!(reports[1].get("resolved_model").is_none());
            assert_eq!(reports[1]["model"], "alias");
            assert_eq!(reports[1]["input_tokens"], 9);
            assert_eq!(reports[1]["output_tokens"], 4);
            assert_eq!(reports[1]["total_tokens"], 13);
        }
    }
}

#[test]
fn simple_completion_failure_reports_only_observed_usage() {
    let _guard = lock_telemetry_test_state();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    let error = anyhow::Error::new(jcode_provider_core::SimpleCompletionError::new(
        anyhow::anyhow!("private provider response content"),
        jcode_provider_core::SimpleCompletionUsage {
            requested_model: Some("private-alias".into()),
            resolved_model: Some("served-model".into()),
            input_tokens: Some(100),
            output_tokens: None,
            cache_read_input_tokens: Some(60),
            cache_creation_input_tokens: None,
            ..Default::default()
        },
        "openai".into(),
        "served-model".into(),
    ))
    .context("completion failed");
    record_simple_completion_failure_usage(Some("failed-side-call"), UsageSource::Sidecar, &error);
    let emitted = TEST_EMITTED_PAYLOADS.lock().unwrap().clone();
    assert_eq!(emitted.len(), 1);
    let report = &emitted[0];
    assert_eq!(report["event"], "usage_report");
    assert_eq!(report["session_id"], "failed-side-call");
    assert_eq!(report["provider"], "openai");
    assert_eq!(report["model"], "served-model");
    assert_eq!(report["requested_model"], "private-alias");
    assert_eq!(report["resolved_model"], "served-model");
    assert_eq!(report["source"], "sidecar");
    assert_eq!(report["input_tokens"], 40);
    assert_eq!(report["output_tokens"], 0);
    assert_eq!(report["cache_read_input_tokens"], 60);
    assert_eq!(report["total_tokens"], 100);
    assert!(
        !report
            .to_string()
            .contains("private provider response content")
    );

    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    record_simple_completion_failure_usage(
        None,
        UsageSource::Compaction,
        &anyhow::anyhow!("untyped"),
    );
    for input_tokens in [None, Some(0)] {
        let empty = jcode_provider_core::SimpleCompletionError::new(
            anyhow::anyhow!("no spend observed"),
            jcode_provider_core::SimpleCompletionUsage {
                input_tokens,
                ..Default::default()
            },
            "openai".into(),
            "served-model".into(),
        )
        .into();
        record_simple_completion_failure_usage(None, UsageSource::Compaction, &empty);
    }
    assert!(TEST_EMITTED_PAYLOADS.lock().unwrap().is_empty());
    jcode_core::env::set_var("JCODE_NO_TELEMETRY", "1");
    record_simple_completion_failure_usage(Some("failed-side-call"), UsageSource::Sidecar, &error);
    jcode_core::env::remove_var("JCODE_NO_TELEMETRY");
    assert!(TEST_EMITTED_PAYLOADS.lock().unwrap().is_empty());
}

#[test]
fn usage_report_respects_opt_out() {
    let _guard = lock_telemetry_test_state();
    TEST_EMITTED_PAYLOADS.lock().unwrap().clear();
    jcode_core::env::set_var("JCODE_NO_TELEMETRY", "1");
    record_provider_usage(
        Some("s"),
        "openai",
        "gpt-5.6-luna",
        UsageSource::Sidecar,
        ProviderUsage {
            input_tokens: 10,
            output_tokens: 10,
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        },
    );
    jcode_core::env::remove_var("JCODE_NO_TELEMETRY");
    assert!(
        TEST_EMITTED_PAYLOADS
            .lock()
            .unwrap()
            .iter()
            .all(|payload| payload["event"] != "usage_report")
    );
}
