use serde_json::Value;
use std::ops::Range;
use std::time::Duration;

pub(super) async fn fetch(
    project_id: &str,
    key_id: &str,
    api_key: &str,
    admin_key: &str,
    month_start: i64,
) -> Option<f64> {
    let get = |path: String| async move {
        let url = format!("https://api.openai.com/v1/organization/{path}");
        let Ok(response) = crate::provider::shared_http_client()
            .get(&url)
            .bearer_auth(admin_key)
            .timeout(Duration::from_secs(10))
            .send()
            .await
        else {
            crate::logging::debug("OpenAI key budget request unavailable");
            return None;
        };
        if response.status().as_u16() != 200 || response.url().as_str() != url {
            return None;
        }
        let Ok(value) = response.json::<Value>().await else {
            crate::logging::debug("Invalid OpenAI key budget response");
            return None;
        };
        Some(value)
    };
    let period = month_start..chrono::Utc::now().timestamp();
    fetch_with(project_id, key_id, api_key, period, get).await
}

fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

async fn fetch_with<F: Future<Output = Option<Value>>>(
    project_id: &str,
    key_id: &str,
    api_key: &str,
    period: Range<i64>,
    get: impl Fn(String) -> F,
) -> Option<f64> {
    if period.is_empty() || !valid_id(project_id, "proj_") || !valid_id(key_id, "key_") {
        return None;
    }
    let key = get(format!("projects/{project_id}/api_keys/{key_id}")).await?;
    let limit = limit_usd(&key, key_id, api_key)?;
    if limit == 0.0 {
        return Some(0.0);
    }
    let costs = get(format!(
        "costs?start_time={}&end_time={}&bucket_width=1d&limit=31\
         &project_ids={project_id}&api_key_ids={key_id}&group_by=api_key_id",
        period.start, period.end
    ))
    .await?;
    let spent = spent_usd(&costs, project_id, key_id, period)?;
    Some((limit - spent).max(0.0))
}

fn limit_usd(key: &Value, key_id: &str, api_key: &str) -> Option<f64> {
    let (prefix, suffix) = key["redacted_value"].as_str()?.split_once("...")?;
    if key["id"] != key_id
        || key["status"] != "active"
        || key["owner_project_access"] != "active"
        || !prefix.starts_with("sk-")
        || suffix.len() < 3
        || prefix.len() + suffix.len() >= api_key.len()
        || !api_key.starts_with(prefix)
        || !api_key.ends_with(suffix)
    {
        return None;
    }

    let cap = &key["spend_limit"];
    if cap["interval"] != "month"
        || !cap["currency"].as_str()?.eq_ignore_ascii_case("USD")
        || cap.get("enabled").is_some_and(|enabled| enabled != true)
    {
        return None;
    }
    // Only the threshold is in cents. Enforcement is inactive until the cap blocks requests.
    let cents = cap["threshold_amount"].as_u64().filter(|&n| n > 0)?;
    match cap["enforcement"]["status"].as_str()? {
        "inactive" => Some(cents as f64 / 100.0),
        "enforcing" => Some(0.0),
        _ => None,
    }
}

fn spent_usd(page: &Value, project_id: &str, key_id: &str, period: Range<i64>) -> Option<f64> {
    const DAY: i64 = 86_400;
    let buckets = page["data"].as_array()?;
    if page["has_more"] != false
        || !page.get("next_page")?.is_null()
        || !(1..=31).contains(&buckets.len())
    {
        return None;
    }
    let mut total = 0.0;
    let mut start = period.start;
    for bucket in buckets {
        let end = bucket["end_time"].as_i64()?;
        // Days must be contiguous from the month boundary. Only the last day may be partial.
        if bucket["start_time"].as_i64()? != start
            || !period.contains(&start)
            || (start - period.start) % DAY != 0
            || !(1..=DAY).contains(&end.checked_sub(start)?)
        {
            return None;
        }
        start = end;
        for row in bucket["results"].as_array()? {
            let amount = &row["amount"];
            let value = amount["value"].as_f64()?;
            if row["api_key_id"] != key_id
                || (!row["project_id"].is_null() && row["project_id"] != project_id)
                || !amount["currency"].as_str()?.eq_ignore_ascii_case("USD")
                || value < 0.0
            {
                return None;
            }
            total += value;
        }
    }
    (start >= period.end && total.is_finite()).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const START: i64 = 1_704_067_200;
    const PERIOD: Range<i64> = START..START + 90000;
    const SECRET: &str = "sk-proj-fixture-only-xyz";

    fn key() -> Value {
        json!({
            "id": "key_one", "redacted_value": "sk-proj-fi...xyz",
            "status": "active", "owner_project_access": "active",
            "spend_limit": {"currency": "USD", "interval": "month", "threshold_amount": 1050,
                            "enforcement": {"status": "inactive"}}
        })
    }

    fn page() -> Value {
        json!({"has_more": false, "next_page": null, "data": [
            {"start_time": START, "end_time": START + 86400, "results": [
                {"api_key_id": "key_one", "amount": {"currency": "usd", "value": 1.25}}
            ]},
            {"start_time": START + 86400, "end_time": START + 90000, "results": [
                {"api_key_id": "key_one", "amount": {"currency": "USD", "value": 2}}
            ]}
        ]})
    }

    #[tokio::test]
    async fn reads_scoped_endpoints_and_returns_remaining_dollars_not_cents() {
        for (cost, remaining) in [(2, 7.25), (12, 0.0)] {
            let get = |path: String| async move {
                match path.as_str() {
                    "projects/proj_one/api_keys/key_one" => Some(key()),
                    "costs?start_time=1704067200&end_time=1704157200&bucket_width=1d&limit=31\
                     &project_ids=proj_one&api_key_ids=key_one&group_by=api_key_id" => {
                        let mut costs = page();
                        costs["data"][1]["results"][0]["amount"]["value"] = json!(cost);
                        Some(costs)
                    }
                    _ => panic!("unexpected budget request"),
                }
            };
            let result = fetch_with("proj_one", "key_one", SECRET, PERIOD, get).await;
            assert_eq!(result, Some(remaining));
        }
    }

    #[test]
    fn requires_safe_ids_and_active_matching_key_with_a_monthly_usd_limit() {
        for id in ["key_", "key_../", "key_x?y", "key_x&y", "key_x%2F", SECRET] {
            assert!(!valid_id(id, "key_"));
        }
        for (field, bad) in [
            ("/id", json!("key_other")),
            ("/redacted_value", json!("sk-other...xyz")),
            ("/redacted_value", json!("sk-proj-fi...abc")),
            ("/status", json!("inactive")),
            ("/owner_project_access", json!("inactive")),
            ("/spend_limit", Value::Null),
            ("/spend_limit/threshold_amount", json!(0)),
            ("/spend_limit/interval", json!("day")),
            ("/spend_limit/currency", json!("EUR")),
        ] {
            let mut metadata = key();
            *metadata.pointer_mut(field).unwrap() = bad;
            assert_eq!(limit_usd(&metadata, "key_one", SECRET), None, "{field}");
        }
        let mut metadata = key();
        metadata["spend_limit"]["enforcement"]["status"] = json!("enforcing");
        assert_eq!(limit_usd(&metadata, "key_one", SECRET), Some(0.0));
        metadata["spend_limit"]["enabled"] = json!(false);
        assert_eq!(limit_usd(&metadata, "key_one", SECRET), None);
    }

    #[test]
    fn distinguishes_zero_spend_from_unscoped_or_incomplete_data() {
        let spent = |page: &Value| spent_usd(page, "proj_one", "key_one", PERIOD);
        let mut empty = page();
        for bucket in empty["data"].as_array_mut().unwrap() {
            bucket["results"] = json!([]);
        }
        assert_eq!(spent(&empty), Some(0.0));
        for (field, bad) in [
            ("/has_more", json!(true)),
            ("/next_page", json!("more")),
            ("/data", json!([])),
            ("/data/1/start_time", json!(START)),
            ("/data/1/end_time", json!(PERIOD.end - 1)),
            ("/data/1/results", Value::Null),
            ("/data/1/results/0/api_key_id", json!("key_other")),
            ("/data/1/results/0/api_key_id", Value::Null),
            ("/data/1/results/0/amount/currency", json!("EUR")),
            ("/data/1/results/0/amount/value", Value::Null),
            ("/data/1/results/0/amount/value", json!(-1)),
        ] {
            let mut costs = page();
            *costs.pointer_mut(field).unwrap() = bad;
            assert_eq!(spent(&costs), None, "{field}");
        }
    }
}
