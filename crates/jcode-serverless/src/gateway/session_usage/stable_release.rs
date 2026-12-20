//! Public release metadata only. Never send tenant credentials or session data.
use serde::Deserialize;
use std::{
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

const LATEST: &str = "https://api.github.com/repos/1jehuang/jcode/releases/latest";
const REFRESH: Duration = Duration::from_secs(5 * 60);
const TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(super) struct Cache(Arc<RwLock<Option<(Instant, String)>>>);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(rename = "published_at")]
    _published_at: chrono::DateTime<chrono::Utc>,
}

impl Release {
    fn stable_tag(self) -> Option<String> {
        let version =
            semver::Version::parse(self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name))
                .ok()?;
        (!self.draft
            && !self.prerelease
            && version.build.is_empty()
            && version.pre.is_empty()
            && self.tag_name.len() <= 128)
            .then_some(self.tag_name)
    }
}

async fn fetch(client: &reqwest::Client, url: &str) -> Option<String> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<Release>().await.ok()?.stable_tag()
}

impl Cache {
    pub(super) fn known(&self, now: Instant) -> Option<String> {
        let entry = self.0.try_read().ok()?;
        let (observed, value) = entry.as_ref()?;
        (now.saturating_duration_since(*observed) < TTL).then(|| value.clone())
    }

    pub(super) fn start(&self) {
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            let Ok(client) = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .user_agent("jcode-gateway")
                .redirect(reqwest::redirect::Policy::none())
                .build()
            else {
                return;
            };
            loop {
                if weak.strong_count() == 0 {
                    break;
                }
                if let Some(tag) = fetch(&client, LATEST).await {
                    let Some(cache) = weak.upgrade() else { break };
                    *cache.write().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), tag));
                }
                tokio::time::sleep(REFRESH).await;
            }
        });
    }

    #[cfg(test)]
    pub(super) fn seed(&self, now: Instant, tag: &str) {
        *self.0.write().unwrap() = Some((now, tag.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn published() -> Value {
        json!({"tag_name":"v12.34.56", "published_at":"2025-08-18T15:30:00Z", "prerelease":false, "draft":false})
    }
    #[test]
    fn parses_only_published_stable_releases() {
        let parse = |value| {
            serde_json::from_value::<Release>(value)
                .ok()
                .and_then(Release::stable_tag)
        };
        assert_eq!(parse(published()).as_deref(), Some("v12.34.56"));
        for (field, invalid) in [
            ("tag_name", json!("canary")),
            ("tag_name", json!("v1.0.0-dev")),
            ("tag_name", json!("1.0.0+sha")),
            ("draft", json!(true)),
            ("prerelease", json!(true)),
            ("published_at", Value::Null),
            ("published_at", json!("not a date")),
        ] {
            let mut fixture = published();
            fixture[field] = invalid;
            assert_eq!(parse(fixture), None, "{field}");
        }
    }
    #[tokio::test]
    async fn status_failure_is_not_a_release() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/release", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for status in ["503 Unavailable", "200 OK"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf).await.unwrap();
                let body = published().to_string();
                stream.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(fetch(&client, &url).await, None);
        assert_eq!(fetch(&client, &url).await.as_deref(), Some("v12.34.56"));
        server.await.unwrap();
    }
    #[test]
    fn baseline_is_frozen_until_next_submission() {
        use super::super::{CompletedTurn, UsageRecords};
        let dir = tempfile::tempdir().unwrap();
        let mut records = UsageRecords::load(dir.path());
        let now = Instant::now();
        records.releases.seed(now, "v1.2.3");
        assert!(records.releases.known(now + TTL).is_none());
        records.submitted("a", "s", "private", None, None, None);
        let mut restarted = UsageRecords::load(dir.path());
        assert!(restarted.releases.known(now).is_none());
        restarted.releases.seed(now, "v4.5.6");
        restarted.record(CompletedTurn {
            tenant: "a".into(),
            session: "s".into(),
            provider: "provider".into(),
            count: 1,
            usage: None,
        });
        let public = &restarted.snapshot(false)[0];
        assert!(public.last_prompt.is_none());
        assert_eq!(public.stable_version_at_use.as_deref(), Some("v1.2.3"));
        let mut cold = UsageRecords::load(dir.path());
        cold.submitted("a", "s", "next", None, None, None);
        assert!(cold.snapshot(true)[0].stable_version_at_use.is_none());
    }
}
