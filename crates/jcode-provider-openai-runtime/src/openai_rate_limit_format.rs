//! Human-readable formatting for OpenAI rate-limit / usage-limit errors.
use super::super::*;

/// Only a structured plan denial can establish an account-wide deadline.
/// The display formatter rounds durations, so never parse its output back.
pub(super) fn quota_reset_unix_ms(body: &str, model: &str, now: u64) -> Option<u64> {
    let Ok(payload) = serde_json::from_str::<Value>(body) else {
        // A plain-text or malformed denial cannot justify suppressing a login.
        return None;
    };
    let error = payload.get("error")?;
    if !["type", "code"]
        .iter()
        .any(|key| error.get(*key).and_then(Value::as_str) == Some("usage_limit_reached"))
        || model.to_ascii_lowercase().contains("spark")
        || ["model", "limit_name", "metered_feature"]
            .iter()
            .any(|key| error.get(*key).is_some_and(|v| !v.is_null()))
    {
        return None;
    }
    // Accommodate monthly plans but reject overflow, stale or implausible
    // times rather than permanently suppressing a login.
    let valid = |at: &u64| *at > now && *at - now <= 32 * 86_400_000;
    let millis = |key: &str| json_nonnegative_seconds(error.get(key)?)?.checked_mul(1000);
    millis("resets_at")
        .filter(valid)
        .or_else(|| now.checked_add(millis("resets_in_seconds")?).filter(valid))
}

pub(crate) fn format_rate_limit_error(body: &str, retry_after: Option<Duration>) -> String {
    let Some(error) = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|payload| payload.get("error").cloned())
    else {
        return format_unstructured_rate_limit_error(body, retry_after);
    };

    let Some(message) = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .map(str::trim)
        .filter(|message| !message.is_empty())
    else {
        return format_unstructured_rate_limit_error(body, retry_after);
    };

    let mut output = format!("Rate limited: {message}");
    ensure_sentence_ending(&mut output);

    if let Some(plan) = error
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
    {
        output.push_str(&format!(" Plan: {plan}."));
    }

    let resets_in = error
        .get("resets_in_seconds")
        .and_then(json_nonnegative_seconds);
    let resets_at = error
        .get("resets_at")
        .and_then(json_timestamp)
        .and_then(|timestamp| chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0))
        .map(|timestamp| timestamp.format("%Y-%m-%d %H:%M UTC").to_string());

    match (resets_in, resets_at) {
        (Some(seconds), Some(timestamp)) => output.push_str(&format!(
            " Resets in {} ({timestamp}).",
            format_compact_duration(Duration::from_secs(seconds))
        )),
        (Some(seconds), None) => output.push_str(&format!(
            " Resets in {}.",
            format_compact_duration(Duration::from_secs(seconds))
        )),
        (None, Some(timestamp)) => output.push_str(&format!(" Resets at {timestamp}.")),
        (None, None) => {}
    }

    if let Some(delay) = retry_after {
        output.push_str(&format!(" Retry after {}.", format_compact_duration(delay)));
    }

    output
}

fn format_unstructured_rate_limit_error(body: &str, retry_after: Option<Duration>) -> String {
    let wait_info = retry_after
        .map(|delay| format!(" (retry after {})", format_compact_duration(delay)))
        .unwrap_or_default();
    format!("Rate limited{wait_info}: {body}")
}

fn ensure_sentence_ending(text: &mut String) {
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
}

fn json_nonnegative_seconds(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse::<u64>().ok())
}

fn json_timestamp(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse::<i64>().ok())
}

fn format_compact_duration(duration: Duration) -> String {
    let total_seconds = duration.as_secs();
    let days = total_seconds / 86_400;
    let hours = total_seconds % 86_400 / 3_600;
    let minutes = total_seconds % 3_600 / 60;
    let seconds = total_seconds % 60;

    if days > 0 {
        let mut parts = vec![format!("{days}d")];
        if hours > 0 {
            parts.push(format!("{hours}h"));
        }
        if minutes > 0 {
            parts.push(format!("{minutes}m"));
        }
        parts.join(" ")
    } else if hours > 0 {
        let mut parts = vec![format!("{hours}h")];
        if minutes > 0 {
            parts.push(format!("{minutes}m"));
        }
        parts.join(" ")
    } else if minutes > 0 {
        let mut parts = vec![format!("{minutes}m")];
        if seconds > 0 {
            parts.push(format!("{seconds}s"));
        }
        parts.join(" ")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_reset_uses_exact_seconds_and_never_promotes_a_burst_or_scoped_limit() {
        let now = 1_800_000_000_123;
        let parse = |body: &str| quota_reset_unix_ms(body, "gpt-5.4", now);
        let body = r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":"3601","retry_after_seconds":1}}"#;
        assert_eq!(parse(body), Some(now + 3_601_000));
        assert_eq!(quota_reset_unix_ms(body, "codex-spark", now), None);
        assert_eq!(
            parse(
                r#"{"error":{"code":"usage_limit_reached","resets_at":1800000099,"resets_in_seconds":200}}"#
            ),
            Some(1_800_000_099_000)
        );
        for body in [
            "usage_limit_reached: reset in 30 seconds",
            r#"{"error":{"type":"rate_limit_error","resets_in_seconds":30}}"#,
            r#"{"error":{"type":"usage_limit_reached","model":"limited","resets_in_seconds":30}}"#,
            r#"{"error":{"type":"usage_limit_reached","resets_at":99}}"#,
            r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":9999999999999999999}}"#,
        ] {
            assert_eq!(parse(body), None, "{body}");
        }
    }

    #[test]
    fn structured_usage_limit_is_human_readable() {
        let body = r#"{"error":{"type":"usage_limit_reached","message":"The usage limit has been reached","plan_type":"team","resets_at":1787286694,"eligible_promo":null,"resets_in_seconds":2608165}}"#;

        let message = format_rate_limit_error(body, None);

        assert_eq!(
            message,
            "Rate limited: The usage limit has been reached. Plan: team. Resets in 30d 4h 29m (2026-08-21 04:31 UTC)."
        );
        assert!(!message.contains('{'));
        assert!(!message.contains("usage_limit_reached"));
        assert!(!message.contains("eligible_promo"));
        assert!(!message.contains("2608165"));
    }

    #[test]
    fn structured_usage_limit_handles_missing_optional_fields() {
        let body = r#"{"error":{"message":"Too many requests"}}"#;

        assert_eq!(
            format_rate_limit_error(body, Some(Duration::from_secs(65))),
            "Rate limited: Too many requests. Retry after 1m 5s."
        );
    }

    #[test]
    fn structured_usage_limit_accepts_string_reset_values() {
        let body = r#"{"error":{"message":"Limit reached.","resets_at":"1787286694","resets_in_seconds":"2608165"}}"#;

        assert_eq!(
            format_rate_limit_error(body, None),
            "Rate limited: Limit reached. Resets in 30d 4h 29m (2026-08-21 04:31 UTC)."
        );
    }

    #[test]
    fn unknown_or_malformed_rate_limit_payload_keeps_original_body() {
        let unknown = r#"{"unexpected":"still useful"}"#;
        assert_eq!(
            format_rate_limit_error(unknown, None),
            format!("Rate limited: {unknown}")
        );

        let malformed = "upstream temporarily unavailable <request 42>";
        assert_eq!(
            format_rate_limit_error(malformed, Some(Duration::from_secs(9))),
            "Rate limited (retry after 9s): upstream temporarily unavailable <request 42>"
        );
    }
}
