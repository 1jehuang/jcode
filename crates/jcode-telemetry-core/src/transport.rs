use super::*;

#[cfg(not(test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PostOutcome {
    Delivered,
    /// Permanent event-level HTTP 4xx rejection: retain for inspection without
    /// treating the endpoint as down or blocking other valid queued reports.
    Rejected,
    /// Transient transport, timeout, or 5xx/429 endpoint outage.
    TransientFailure,
}

#[cfg(not(test))]
pub(super) fn post_payload_outcome(payload: serde_json::Value, timeout: Duration) -> PostOutcome {
    if payload["event"] == "usage_report" && !is_enabled() {
        return PostOutcome::TransientFailure;
    }
    // Spend delivery must survive an unrelated activity event tripping the
    // legacy circuit breaker. Older workers can reject newer activity schemas.
    let breaker_exempt = payload_is_breaker_exempt(&payload);
    if TELEMETRY_PERMANENTLY_REJECTED.load(Ordering::Relaxed) && !breaker_exempt {
        return PostOutcome::Rejected;
    }
    // Newer event types can reach an older worker that rejects them as unknown.
    // That must only drop the one payload, never disable all telemetry.
    let client = TELEMETRY_HTTP_CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(jcode_provider_core::JCODE_USER_AGENT)
            .build()
            .expect("telemetry HTTP client should build")
    });
    match client
        .post(telemetry_endpoint(&payload))
        .timeout(timeout)
        .json(&payload)
        .send()
    {
        Ok(response) if response.status().is_success() => {
            if payload["event"] == "usage_report" {
                if usage_outbox::acknowledged(response, &payload) {
                    PostOutcome::Delivered
                } else {
                    PostOutcome::TransientFailure
                }
            } else {
                PostOutcome::Delivered
            }
        }
        Ok(response) => {
            let status = response.status();
            let permanent = telemetry_status_is_permanent(status.as_u16());
            if permanent && !breaker_exempt {
                TELEMETRY_PERMANENTLY_REJECTED.store(true, Ordering::Relaxed);
                logging::warn(&format!(
                    "telemetry endpoint permanently rejected payload with HTTP {status}; suppressing telemetry delivery for this process"
                ));
            } else {
                logging::warn(&format!(
                    "telemetry endpoint rejected payload with HTTP {status}"
                ));
            }
            if permanent {
                PostOutcome::Rejected
            } else {
                PostOutcome::TransientFailure
            }
        }
        Err(err) => {
            logging::warn(&format!("telemetry payload send failed: {err}"));
            PostOutcome::TransientFailure
        }
    }
}

#[cfg(not(test))]
pub(super) fn post_payload(payload: serde_json::Value, timeout: Duration) -> bool {
    post_payload_outcome(payload, timeout) == PostOutcome::Delivered
}

#[cfg(not(test))]
pub(super) fn post_payload_with_retry_outcome(
    payload: serde_json::Value,
    timeout: Duration,
) -> PostOutcome {
    const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(200), Duration::from_millis(800)];
    match post_payload_outcome(payload.clone(), timeout) {
        PostOutcome::Delivered => return PostOutcome::Delivered,
        PostOutcome::Rejected => return PostOutcome::Rejected,
        PostOutcome::TransientFailure => {}
    }
    for delay in RETRY_DELAYS {
        if TELEMETRY_PERMANENTLY_REJECTED.load(Ordering::Relaxed)
            && !payload_is_breaker_exempt(&payload)
        {
            return PostOutcome::Rejected;
        }
        std::thread::sleep(delay);
        match post_payload_outcome(payload.clone(), timeout) {
            PostOutcome::Delivered => return PostOutcome::Delivered,
            PostOutcome::Rejected => return PostOutcome::Rejected,
            PostOutcome::TransientFailure => {}
        }
    }
    PostOutcome::TransientFailure
}

#[cfg(not(test))]
pub(super) fn post_payload_with_retry(payload: serde_json::Value, timeout: Duration) -> bool {
    post_payload_with_retry_outcome(payload, timeout) == PostOutcome::Delivered
}

#[cfg(not(test))]
pub(super) fn post_transcript_payload(payload: serde_json::Value, timeout: Duration) -> bool {
    let client = TELEMETRY_HTTP_CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(jcode_provider_core::JCODE_USER_AGENT)
            .build()
            .expect("telemetry HTTP client should build")
    });
    match client
        .post(TRANSCRIPT_ENDPOINT)
        .timeout(timeout)
        .json(&payload)
        .send()
    {
        Ok(response) if response.status().is_success() => true,
        Ok(response) => {
            logging::warn(&format!(
                "transcript endpoint rejected upload with HTTP {}",
                response.status()
            ));
            false
        }
        Err(err) => {
            logging::warn(&format!("transcript upload failed: {err}"));
            false
        }
    }
}
