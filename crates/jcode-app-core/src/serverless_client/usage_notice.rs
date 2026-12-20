//! Human-readable serverless session-hour exhaustion notices.

const DEFAULT_UPGRADE_URL: &str = "https://jcode.sh/pricing";

/// Recognize the gateway's structured quota response without mistaking unrelated
/// HTTP failures (or successful responses) for an exhausted monthly allowance.
pub(super) fn from_response(status: reqwest::StatusCode, body: &str) -> Option<String> {
    if status.is_success() {
        return None;
    }
    let Ok(response) = serde_json::from_str::<serde_json::Value>(body) else {
        return None;
    };
    if response.get("code")?.as_str()? != "serverless_hours_exhausted" {
        return None;
    }

    let mut notice = "Your monthly serverless session-hours allowance is exhausted.".to_string();
    let seconds = |key: &str| {
        response
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
    };
    if let (Some(used), Some(limit)) = (seconds("used_seconds"), seconds("limit_seconds")) {
        notice.push_str(&format!(
            " Used {:.2} of {:.2} serverless session hours this month.",
            used / 3600.0,
            limit / 3600.0
        ));
    }
    if let Some(reset) = response
        .get("reset_at_unix_s")
        .and_then(serde_json::Value::as_i64)
        .filter(|timestamp| *timestamp >= 0)
        .and_then(|timestamp| chrono::DateTime::from_timestamp(timestamp, 0))
    {
        notice.push_str(&format!(
            " Allowance resets at {} UTC.",
            reset.format("%Y-%m-%d %H:%M:%S")
        ));
    } else {
        notice.push_str(" Allowance resets next calendar month.");
    }
    let upgrade_url = response
        .get("upgrade_url")
        .and_then(serde_json::Value::as_str)
        .filter(|url| safe_upgrade_url(url))
        .unwrap_or(DEFAULT_UPGRADE_URL);
    notice.push_str(&format!(
        " Upgrade: {upgrade_url}. Local sessions remain unrestricted. Continue locally with --no-serverless."
    ));
    Some(notice)
}

fn safe_upgrade_url(value: &str) -> bool {
    // Do not echo terminal escapes, deceptive userinfo, or arbitrary hosts from
    // gateway error bodies into a user-facing purchase link.
    if value
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str() == Some("jcode.sh")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    fn exhausted(upgrade_url: &str) -> String {
        serde_json::json!({
            "code": "serverless_hours_exhausted",
            "used_seconds": 180000.0,
            "limit_seconds": 180000.0,
            "remaining_seconds": 0.0,
            "reset_at_unix_s": 1798761600_u64,
            "upgrade_url": upgrade_url,
        })
        .to_string()
    }

    #[test]
    fn monthly_exhaustion_explains_reset_upgrade_and_unrestricted_local_sessions() {
        let notice = from_response(
            StatusCode::TOO_MANY_REQUESTS,
            &exhausted(DEFAULT_UPGRADE_URL),
        )
        .unwrap();
        assert!(notice.contains("monthly serverless session-hours allowance is exhausted"));
        assert!(notice.contains("50.00 of 50.00 serverless session hours"));
        assert!(notice.contains("2027-01-01 00:00:00 UTC"));
        assert!(notice.contains(DEFAULT_UPGRADE_URL));
        assert!(notice.contains("Local sessions remain unrestricted"));
        assert!(notice.contains("--no-serverless"));
        assert!(!notice.contains("token"));
    }

    #[test]
    fn unrelated_or_successful_responses_are_not_quota_notices() {
        for body in ["not json", "{}", r#"{"code":"other_error"}"#] {
            assert!(from_response(StatusCode::TOO_MANY_REQUESTS, body).is_none());
        }
        assert!(from_response(StatusCode::OK, &exhausted(DEFAULT_UPGRADE_URL)).is_none());
    }

    #[test]
    fn unsafe_upgrade_urls_use_official_fallback() {
        for url in [
            "javascript:alert(1)",
            "http://jcode.sh/pricing",
            "https://evil.example/pricing",
            "https://jcode.sh.evil.example/pricing",
            "https://attacker@jcode.sh/pricing",
            "https://jcode.sh:8443/pricing",
            "https://jcode.sh/pricing\n\u{1b}[31m",
        ] {
            let notice = from_response(StatusCode::PAYMENT_REQUIRED, &exhausted(url)).unwrap();
            assert!(notice.contains(&format!("Upgrade: {DEFAULT_UPGRADE_URL}.")));
            assert!(!notice.contains('\u{1b}'));
        }
        assert!(safe_upgrade_url("https://jcode.sh/pricing?plan=pro"));
    }

    #[test]
    fn malformed_optional_fields_still_explain_exhaustion_safely() {
        let body = serde_json::json!({
            "code": "serverless_hours_exhausted",
            "used_seconds": -1,
            "limit_seconds": "invalid",
            "reset_at_unix_s": u64::MAX,
        })
        .to_string();
        let notice = from_response(StatusCode::FORBIDDEN, &body).unwrap();
        assert!(notice.contains("next calendar month"));
        assert!(!notice.contains("Used"));
        assert!(notice.contains(DEFAULT_UPGRADE_URL));
        assert!(notice.contains("--no-serverless"));
    }
}
