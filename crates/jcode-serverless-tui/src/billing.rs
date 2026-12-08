//! Explicit, read-only Cost Explorer resource scope. Never retry without filters.
use super::{DashboardState, runtime::dashboard_lock, widgets::*};
use anyhow::{Context, Result, ensure};
use chrono::{Datelike, Months, NaiveDate, Utc};
use ratatui::text::Line;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
pub(super) struct Report(Vec<String>);
impl Report {
    pub(super) fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let mut rows = vec![fit_line(
            vec![bold(
                "Historical infrastructure · AWS Cost Explorer",
                HEADER,
            )],
            width,
        )];
        if self.0.is_empty() {
            rows.push(fit_line(
                vec![s("Unavailable: no live billing report.", MUTED)],
                width,
            ));
        }
        rows.extend(
            self.0
                .iter()
                .map(|r| fit_line(vec![s(r.clone(), MUTED)], width)),
        );
        rows
    }
}
#[derive(Debug)]
struct Scope {
    account: String,
    key: String,
    value: String,
    start: NaiveDate,
}
impl Scope {
    fn configured() -> Result<Self> {
        let get = |suffix: &str| {
            jcode_env::var(format!("JCODE_SERVERLESS_BILLING_{suffix}"))
                .with_context(|| format!("missing or non-Unicode billing {suffix}"))
        };
        let scope = Self {
            account: get("ACCOUNT")?,
            key: get("TAG_KEY")?,
            value: get("TAG_VALUE")?,
            start: get("START")?
                .parse()
                .context("invalid billing START date")?,
        };
        ensure!(
            scope.account.len() == 12
                && scope.account.bytes().all(|b| b.is_ascii_digit())
                && [&scope.key, &scope.value]
                    .into_iter()
                    .all(|s| !s.trim().is_empty() && !s.chars().any(char::is_control)),
            "invalid billing account or tag"
        );
        Ok(scope)
    }
    fn filter(&self) -> Value {
        json!({"And":[{"Dimensions":{"Key":"LINKED_ACCOUNT","Values":[self.account]}},{"Tags":{"Key":self.key,"Values":[self.value],"MatchOptions":["EQUALS","CASE_SENSITIVE"]}}]})
    }
}
// Exact fixed-point accumulation, rejecting rather than rounding unexpected precision.
const SCALE: i128 = 1_000_000_000_000;
fn units(raw: &str) -> Option<i128> {
    let s = raw.strip_prefix('-').unwrap_or(raw);
    let (w, f) = s.split_once('.').unwrap_or((s, ""));
    if w.is_empty() || f.len() > 12 || !w.bytes().chain(f.bytes()).all(|x| x.is_ascii_digit()) {
        return None;
    }
    let digits = |text: &str| {
        text.bytes().try_fold(0i128, |n, b| {
            n.checked_mul(10)?.checked_add(i128::from(b - b'0'))
        })
    };
    let v = digits(w)?
        .checked_mul(SCALE)?
        .checked_add(digits(f)?.checked_mul(10i128.pow(12 - f.len() as u32))?)?;
    if raw.starts_with('-') {
        v.checked_neg()
    } else {
        Some(v)
    }
}
fn usd(n: i128) -> String {
    let a = n.unsigned_abs();
    let scale = SCALE as u128;
    let sign = if n < 0 { "-" } else { "" };
    let fraction = format!("{:012}", a % scale);
    format!("{sign}{}.{:0<2}", a / scale, fraction.trim_end_matches('0'))
}
fn totals(v: &Value, scope: &Scope, end: NaiveDate) -> Result<(i128, NaiveDate, Option<i128>)> {
    if v.get("NextPageToken").is_some() {
        anyhow::bail!("incomplete or inconsistent billing data");
    }
    let mut cursor = scope.start;
    let mut confirmed = 0i128;
    let mut cutoff = cursor;
    let mut provisional = None::<i128>;
    let group = json!([format!("{}${}", scope.key, scope.value)]);
    for r in v["ResultsByTime"]
        .as_array()
        .context("missing billing rows")?
    {
        let a = r["TimePeriod"]["Start"]
            .as_str()
            .context("missing billing field")?
            .parse::<NaiveDate>()
            .context("invalid period start")?;
        let b = r["TimePeriod"]["End"]
            .as_str()
            .context("missing billing field")?
            .parse::<NaiveDate>()
            .context("invalid period end")?;
        if a != cursor
            || a >= end
            || b != end.min(
                a.with_day(1)
                    .and_then(|d| d.checked_add_months(Months::new(1)))
                    .context("period date overflow")?,
            )
        {
            anyhow::bail!("incomplete or inconsistent billing data");
        }
        let [g] = r["Groups"]
            .as_array()
            .context("missing billing rows")?
            .as_slice()
        else {
            anyhow::bail!("incomplete or inconsistent billing data");
        };
        let m = &g["Metrics"]["UnblendedCost"];
        if g["Keys"] != group || m["Unit"] != "USD" {
            anyhow::bail!("incomplete or inconsistent billing data");
        }
        let n = units(m["Amount"].as_str().context("missing billing amount")?)
            .context("invalid billing amount")?;
        if r["Estimated"].as_bool().context("missing estimate flag")? {
            provisional = Some(
                provisional
                    .unwrap_or(0)
                    .checked_add(n)
                    .context("billing sum overflow")?,
            );
        } else if provisional.is_none() {
            confirmed = confirmed.checked_add(n).context("billing sum overflow")?;
            cutoff = b;
        } else {
            anyhow::bail!("incomplete or inconsistent billing data");
        }
        cursor = b;
    }
    ensure!(
        cursor == end && cursor > scope.start,
        "billing period not fully covered"
    );
    Ok((confirmed, cutoff, provisional))
}
fn fetch(scope: &Scope) -> Report {
    let end = Utc::now().date_naive();
    let mut rows = vec![
        format!("Account {} · {}={}", scope.account, scope.key, scope.value),
        format!("Requested {} to {end} (UTC, end exclusive)", scope.start),
    ];
    let response = || {
        ensure!(scope.start < end, "billing start must precede today");
        let out = jcode_env::command("aws")
            .env("AWS_PAGER", "")
            .args([
                "ce",
                "get-cost-and-usage",
                "--region",
                "us-east-1",
                "--time-period",
                &format!("Start={},End={end}", scope.start),
                "--granularity",
                "MONTHLY",
                "--metrics",
                "UnblendedCost",
                "--filter",
                &scope.filter().to_string(),
                "--group-by",
                &serde_json::json!([{"Type":"TAG","Key":scope.key}]).to_string(),
                "--no-paginate",
                "--output",
                "json",
                "--cli-connect-timeout",
                "5",
                "--cli-read-timeout",
                "20",
            ])
            .output()
            .context("could not run AWS CLI")?;
        ensure!(out.status.success(), "AWS CLI failed ({})", out.status);
        totals(
            &serde_json::from_slice(&out.stdout).context("invalid AWS billing JSON")?,
            scope,
            end,
        )
    };
    match response() {
        Ok((actual, cutoff, est)) => {
            if cutoff > scope.start {
                rows.push(format!(
                    "Actual ${} · {} to {cutoff} (exclusive)",
                    usd(actual),
                    scope.start
                ));
            } else {
                rows.push("Actual unavailable: all periods provisional.".into());
            }
            if let Some(n) = est {
                rows.push(format!(
                    "Provisional ${} · {cutoff} to {end} (excluded)",
                    usd(n)
                ));
            }
        }
        Err(error) => rows.push(format!("Unavailable: {error}.")),
    }
    rows.push("Tagged unblended USD only. Untagged/shared costs excluded.".into());
    Report(rows)
}
pub(super) fn start(shared: Arc<Mutex<DashboardState>>) {
    let scope = match Scope::configured() {
        Ok(scope) => scope,
        Err(error) => {
            dashboard_lock(&shared).billing = Report(vec![
                format!("Unavailable: {error}."),
                "See dashboard README for JCODE_SERVERLESS_BILLING_* settings.".into(),
            ]);
            return;
        }
    };
    std::thread::spawn(move || {
        loop {
            let report = fetch(&scope);
            dashboard_lock(&shared).billing = report;
            std::thread::sleep(Duration::from_secs(86400));
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cumulative_cost_requires_consecutive_exact_tag_groups() {
        let scope = Scope {
            account: "123456789012".into(),
            key: "Deployment".into(),
            value: "serverless".into(),
            start: "2026-09-14".parse().unwrap(),
        };
        assert_eq!(
            scope.filter()["And"][0]["Dimensions"]["Values"],
            json!([scope.account])
        );
        assert_eq!(
            scope.filter()["And"][1]["Tags"]["Values"],
            json!([scope.value])
        );
        let row = |a: &str, b: &str, n: &str, e: bool| json!({"TimePeriod":{"Start":a,"End":b},"Estimated":e,"Groups":[{"Keys":["Deployment$serverless"],"Metrics":{"UnblendedCost":{"Unit":"USD","Amount":n}}}]});
        let end = "2026-11-07".parse().unwrap();
        let mut v = json!({"ResultsByTime":[row("2026-09-14","2026-10-01","3.0001",false),row("2026-10-01","2026-11-01","-0.5",false),row("2026-11-01","2026-11-07","1.2",true)]});
        let (n, cut, p) = totals(&v, &scope, end).unwrap();
        assert_eq!(usd(n), "2.5001");
        assert_eq!(cut.to_string(), "2026-11-01");
        assert_eq!(usd(p.unwrap()), "1.20");
        v["ResultsByTime"][0]["Groups"][0]["Keys"] = json!(["Deployment$other"]);
        assert!(totals(&v, &scope, end).is_err());
        v["ResultsByTime"].as_array_mut().unwrap().remove(0);
        assert!(totals(&v, &scope, end).is_err());
    }
}
