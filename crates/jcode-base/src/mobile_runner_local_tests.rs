//! Uses a loopback HTTP fixture only. No live mobile API is contacted.

use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Request {
    line: String,
    auth: String,
    body: serde_json::Value,
    body_bytes: Vec<u8>,
}

/// Answers each request with the next canned JSON body.
async fn api(
    replies: Vec<(u16, serde_json::Value)>,
) -> (String, tokio::task::JoinHandle<Vec<Request>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut seen = Vec::new();
        for (status, reply) in replies {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut raw = Vec::new();
            let (head_len, body_len) = loop {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "request ended early");
                raw.extend_from_slice(&chunk[..n]);
                if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    break (end + 4, len);
                }
            };
            while raw.len() < head_len + body_len {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                assert!(n > 0, "body ended early");
                raw.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&raw[..head_len]).into_owned();
            seen.push(Request {
                line: head.lines().next().unwrap().to_string(),
                auth: head
                    .lines()
                    .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                    .unwrap_or_default()
                    .to_string(),
                body: serde_json::from_slice(&raw[head_len..head_len + body_len]).unwrap(),
                body_bytes: raw[head_len..head_len + body_len].to_vec(),
            });
            let body = reply.to_string();
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
        seen
    });
    (base, task)
}

#[derive(Default)]
struct FakeHost {
    live: Vec<LiveSession>,
    contexts: HashMap<String, LiveSessionContext>,
    usage: LiveAccountUsage,
    usage_reads: AtomicUsize,
    fail: Option<&'static str>,
    delivered: Mutex<Vec<(String, String)>>,
    claims: Mutex<Vec<(String, String)>>,
    inline_html: Mutex<Vec<bool>>,
    images: Mutex<Vec<(String, String)>>,
    accepts_images: bool,
    result_id: Option<&'static str>,
    created: Mutex<Vec<(String, LocalSessionAction)>>,
    fresh: Mutex<Option<FreshSession>>,
}

impl LocalSessionActions for FakeHost {
    fn create<'a>(
        &'a self,
        source: &'a str,
        action: LocalSessionAction,
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            self.created.lock().unwrap().push((source.into(), action));
            Ok(self.result_id.unwrap().to_owned())
        })
    }

    fn fresh_session<'a>(
        &'a self,
        id: &'a str,
        _machine: &'a str,
    ) -> BoxFuture<'a, Option<FreshSession>> {
        assert_eq!(Some(id), self.result_id);
        Box::pin(async { self.fresh.lock().unwrap().take() })
    }
}

impl LocalSessionHost for FakeHost {
    fn session_actions(&self) -> Option<&dyn LocalSessionActions> {
        self.result_id.map(|_| self as &dyn LocalSessionActions)
    }

    fn live_sessions(&self) -> BoxFuture<'_, Vec<LiveSession>> {
        Box::pin(async { self.live.clone() })
    }
    fn live_contexts<'a>(
        &'a self,
        sessions: &'a [LiveSession],
        _machine: &'a str,
    ) -> BoxFuture<'a, HashMap<String, LiveSessionContext>> {
        assert!(!sessions.is_empty() && sessions.len() <= MAX_REPORTED_SESSIONS);
        Box::pin(async { self.contexts.clone() })
    }
    fn cached_account_usage(&self) -> LiveAccountUsage {
        self.usage_reads.fetch_add(1, Ordering::Relaxed);
        self.usage.clone()
    }
    fn deliver_claimed_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        inline_html: bool,
        command_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        self.claims
            .lock()
            .unwrap()
            .push((session_id.into(), command_id.into()));
        self.deliver_prompt(session_id, text, images, inline_html)
    }
    fn deliver_prompt<'a>(
        &'a self,
        session_id: &'a str,
        text: &'a str,
        images: Vec<(String, String)>,
        inline_html: bool,
    ) -> BoxFuture<'a, Result<()>> {
        self.inline_html.lock().unwrap().push(inline_html);
        if self.accepts_images {
            self.images.lock().unwrap().extend(images);
            return self.deliver(session_id, text);
        }
        self.deliver_images(session_id, text, images)
    }
    fn deliver<'a>(&'a self, session_id: &'a str, text: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Some(message) = self.fail {
                anyhow::bail!(message);
            }
            self.delivered
                .lock()
                .unwrap()
                .push((session_id.to_string(), text.to_string()));
            Ok(())
        })
    }
}

fn live(id: &str, busy: bool) -> LiveSession {
    LiveSession {
        session_id: id.to_string(),
        busy,
    }
}

fn message(session: &str, text: &str) -> serde_json::Value {
    serde_json::json!({"command": {"command_id": "cmd-1", "kind": "message", "session_id": session,
        "text": text, "status": "running", "target": "local"}})
}

#[test]
fn mobile_close_is_never_a_prompt_and_requires_an_idle_matching_generation() {
    use serde_json::json;
    let token = "a".repeat(32);
    let session = live("session_a", false);
    let command = json!({"command_id":"cmd-1","kind":"local_close", "session_id":"session_a",
        "text":"", "images":[], "status":"running", "target":"local",
        "close_token":token, "expires_at_ms": 20000});
    assert_eq!(
        close_deadline(&command, &session, &token, 5000).unwrap(),
        20000
    );
    assert!(action_kind(&command).is_err());
    for (field, value) in [
        ("session_id", json!("other")),
        ("kind", json!("message")),
        ("target", json!("cloud")),
        ("close_token", json!("b".repeat(32))),
        ("status", json!("queued")),
        ("expires_at_ms", json!(5000)),
        ("expires_at_ms", json!(20001)),
        ("expires_at_ms", json!(null)),
        ("images", json!([{}])),
        ("text", json!(" ")),
        ("path", json!("/tmp")),
        ("pid", json!(123)),
        ("supports_inline_html", json!(true)),
    ] {
        let mut bad = command.clone();
        bad[field] = value;
        assert!(
            close_deadline(&bad, &session, &token, 5000).is_err(),
            "{field}"
        );
    }
    let busy = live("session_a", true);
    assert!(close_deadline(&command, &busy, &token, 5000).is_err());
    let rows = serde_json::to_value(ClaimLocalSessions {
        sessions: &[session, busy, live("bad", false), live("legacy", false)],
        contexts: &Default::default(),
        close_tokens: &HashMap::from([
            ("session_a".into(), token.clone()),
            ("bad".into(), "invalid".into()),
        ]),
    })
    .unwrap();
    assert_eq!(rows[0]["close_token"], token);
    for row in &rows.as_array().unwrap()[1..] {
        assert!(row.get("close_token").is_none());
    }
}

async fn assert_legacy_claim_bytes(machine: &str, sessions: &[LiveSession]) {
    let legacy_sessions: Vec<_> = sessions
        .iter()
        .map(|session| serde_json::json!({"session_id": session.session_id, "busy": session.busy}))
        .collect();
    let expected = serde_json::to_vec(&serde_json::json!({
        "machine": machine, "sessions": legacy_sessions, "supports_attachment_refs": true, "supports_images": true
    }))
    .unwrap();
    let (base, server) = api(vec![(200, serde_json::json!({"command": null}))]).await;
    assert!(
        claim_local(
            &reqwest::Client::new(),
            &base,
            "k",
            machine,
            ClaimLocalSessions {
                sessions,
                contexts: &HashMap::new(),
                close_tokens: &HashMap::new(),
            },
            false,
        )
        .await
        .unwrap()
        .is_none()
    );
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body_bytes, expected);
}

#[tokio::test]
async fn claim_bytes_match_legacy_empty_sessions() {
    assert_legacy_claim_bytes("laptop", &[]).await;
    assert_eq!(
        serde_json::to_vec(&ClaimLocalRequest {
            machine: "laptop",
            sessions: ClaimLocalSessions {
                sessions: &[],
                contexts: &HashMap::new(),
                close_tokens: &HashMap::new(),
            },
            supports_attachment_refs: true,
            supports_images: true,
            supports_session_actions: false,
        })
        .unwrap(),
        br#"{"machine":"laptop","sessions":[],"supports_attachment_refs":true,"supports_images":true}"#
    );
}

#[tokio::test]
async fn claim_bytes_match_legacy_unicode_and_escaping() {
    assert_legacy_claim_bytes(
        "电脑 💻\n\"\\",
        &[live("会話_💬\t\"\\", true), live("é_\u{0000}", false)],
    )
    .await;
}

#[tokio::test]
async fn claim_bytes_match_legacy_ninety_sessions() {
    let sessions: Vec<_> = (0..90)
        .map(|i| live(&format!("session_{i:03}"), i % 2 == 0))
        .collect();
    assert_eq!(sessions.len(), MAX_REPORTED_SESSIONS);
    assert_legacy_claim_bytes("laptop", &sessions).await;
}

#[tokio::test]
async fn context_stays_with_each_reported_session_without_affecting_claims() {
    use crate::mobile_runner::MobileRuntime::{Local, Serverless};
    use jcode_provider_core::ResolvedCredential::{ApiKey, Oauth};
    use serde_json::json;
    let (base, server) = api(vec![
        (200, message("session_api", "still deliver")),
        (200, json!({})),
    ])
    .await;
    let cost = Some(jcode_provider_core::SessionApiCost {
        nanos: 12345678,
        partial: true,
    });
    let mut oauth = LiveSessionContext::new(
        Some(Serverless),
        Some("Jcode Cloud".into()),
        Some("demo".into()),
        Some("vendor/model".into()),
        Some(Oauth),
        Some("s***e@example.test".into()),
    )
    .unwrap();
    oauth.include_provider("Claude", cost);
    let mut api_context = LiveSessionContext::new(
        Some(Local),
        Some("desk".into()),
        None,
        None,
        Some(ApiKey),
        Some("u*@example.test".into()),
    )
    .unwrap();
    api_context.include_provider("OpenAI", cost);
    let host = FakeHost {
        live: vec![
            live("session_api", false),
            live("session_empty", false),
            live("session_oauth", false),
            live("session_oauth", true),
        ],
        contexts: HashMap::from([
            ("session_api".into(), api_context),
            ("session_oauth".into(), oauth.clone()),
            ("not_reported".into(), oauth),
        ]),
        ..Default::default()
    };
    assert!(
        run_local_once(&reqwest::Client::new(), &base, "k", "desk", &host)
            .await
            .unwrap()
    );
    let requests = server.await.unwrap();
    assert_eq!(
        requests[0].body,
        json!({"machine":"desk", "supports_attachment_refs":true, "supports_images":true, "sessions":[
            {"session_id":"session_oauth","busy":true,"context":{"runtime":"serverless",
             "execution_machine":"Jcode Cloud","repo":"demo","model":"vendor/model",
             "provider":"anthropic","auth_method":"oauth","account_masked_email":"s***e@example.test"}},
            {"session_id":"session_api","busy":false,"context":{"runtime":"local",
             "execution_machine":"desk","auth_method":"api_key","provider":"openai",
             "session_api_cost":{"nanos":"12345678","partial":true}}},
            {"session_id":"session_empty","busy":false}
        ]})
    );
    assert_eq!(
        requests[1].body,
        json!({"status":"done","session_id":"session_api"})
    );
    assert_eq!(host.delivered.lock().unwrap().len(), 1);
}

#[test]
fn context_drops_raw_or_malformed_identity_routes_and_paths() {
    use jcode_provider_core::ResolvedCredential::Oauth;
    for private in [
        "serverless",
        "worker",
        "claude:private",
        "openai-oauth@work",
        "openai-api",
        "custom-profile",
        "raw@example.test",
    ] {
        let mut context = LiveSessionContext::default();
        context.include_provider(
            private,
            Some(jcode_provider_core::SessionApiCost {
                nanos: 9,
                partial: false,
            }),
        );
        assert_eq!(
            serde_json::to_value(context).unwrap(),
            serde_json::json!({})
        );
    }
    let masked = |email: &str| {
        serde_json::to_value(LiveSessionContext::new(
            None,
            None,
            None,
            None,
            Some(Oauth),
            Some(email.into()),
        ))
        .unwrap()
    };
    for bad in [
        "nickname",
        "raw@example.test",
        "a*@invalid@example.test",
        "t***z@/tmp/path",
        "a**@example.test",
        "a*@example.test\n",
        &format!("a*@{}", "a".repeat(252)),
    ] {
        assert_eq!(masked(bad), serde_json::json!({"auth_method":"oauth"}));
    }
    for good in ["a*@test.example", "é***界@example.test"] {
        assert_eq!(masked(good)["account_masked_email"], good);
    }
    for model in [
        "unknown",
        "openai (runtime.jcode.sh)",
        "openai-oauth@private:model",
        "https://private/model",
        "sk-private",
        "model\r",
        &"m".repeat(201),
    ] {
        assert!(
            LiveSessionContext::new(
                None,
                Some("C:\\dir".into()),
                Some("/private/repo".into()),
                Some(model.into()),
                None,
                Some("a*@example.test".into())
            )
            .is_none()
        );
    }
}

#[tokio::test]
async fn machine_limits_are_read_once_on_the_first_reported_context_and_delivery_continues() {
    use serde_json::json;
    let (base, server) = api(vec![
        (200, message("session_080", "hello")),
        (200, json!({})),
    ])
    .await;
    let machine = "🖥".repeat(200);
    let context = LiveSessionContext::new(
        Some(crate::mobile_runner::MobileRuntime::Local),
        Some(machine.clone()),
        Some(machine.clone()),
        Some(machine.clone()),
        Some(jcode_provider_core::ResolvedCredential::Oauth),
        Some(format!("a***b@{}", "界".repeat(248))),
    )
    .unwrap();
    let sessions: Vec<_> = (0..100)
        .rev()
        .map(|i| live(&format!("session_{i:03}"), i == 90 || i == 91))
        .collect();
    let account = serde_json::from_value(json!({
        "label":"private-slot", "email":format!("private@{}", "界".repeat(248)),
        "exhausted":false, "five_hour_ratio":0.25,
    }))
    .unwrap();
    let host = FakeHost {
        contexts: sessions
            .iter()
            .filter(|s| s.session_id != "session_090")
            .map(|s| (s.session_id.clone(), context.clone()))
            .collect(),
        live: sessions,
        usage: LiveAccountUsage::from_snapshots(&[], &vec![account; 100], &Default::default(), 1),
        ..Default::default()
    };
    assert!(
        run_local_once(
            &reqwest::Client::new(),
            &base,
            "fixture-key",
            &machine,
            &host
        )
        .await
        .unwrap()
    );
    let requests = server.await.unwrap();
    assert_eq!(host.usage_reads.load(Ordering::Relaxed), 1);
    assert_eq!(host.delivered.lock().unwrap().len(), 1);
    assert!(requests[0].auth.ends_with("Bearer fixture-key"));
    assert!(requests[0].body_bytes.len() < 4 * 1024 * 1024);
    let sessions = requests[0].body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), MAX_REPORTED_SESSIONS);
    assert_eq!(sessions[0]["session_id"], "session_090");
    assert!(sessions[0].get("context").is_none());
    assert_eq!(sessions[1]["session_id"], "session_091");
    let usage = &sessions[1]["context"]["account_usage"];
    assert!(serde_json::to_vec(usage).unwrap().len() <= 8192);
    assert_eq!(usage[0]["windows"], json!([{"label":"5h", "left_pct":75}]));
    assert!(!usage.to_string().contains("private"));
    assert!(
        sessions[2..]
            .iter()
            .all(|s| s["context"].get("account_usage").is_none())
    );
    assert_eq!(
        requests[1].body,
        json!({"status":"done","session_id":"session_080"})
    );
}

#[tokio::test]
async fn inline_html_claim_is_scoped_to_one_local_prompt() {
    let host = FakeHost {
        live: vec![live("session_a", false)],
        ..Default::default()
    };
    let mut preview = message("session_a", "draw");
    let command = "3d39d64e-8db0-474b-8883-2c563d09624d";
    preview["command"]["command_id"] = command.into();
    preview["command"]["client_id"] = "not-the-receipt".into();
    preview["command"]["supports_inline_html"] = true.into();
    for (id, claim) in [(command, preview), ("cmd-1", message("session_a", "plain"))] {
        let (base, server) = api(vec![
            (200, claim),
            (200, serde_json::json!({"command":{"status":"done"}})),
        ])
        .await;
        assert!(
            run_local_once(&reqwest::Client::new(), &base, "key", "laptop", &host)
                .await
                .unwrap()
        );
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].line,
            format!("POST /mobile/commands/{id}/complete HTTP/1.1")
        );
    }
    assert_eq!(
        *host.claims.lock().unwrap(),
        [
            ("session_a".into(), command.into()),
            ("session_a".into(), "cmd-1".into())
        ]
    );
    assert_eq!(
        *host.delivered.lock().unwrap(),
        [
            ("session_a".into(), "draw".into()),
            ("session_a".into(), "plain".into())
        ]
    );
    assert_eq!(*host.inline_html.lock().unwrap(), vec![true, false]);
}

#[tokio::test]
async fn reports_live_sessions_and_delivers_the_claimed_message_once() {
    let (base, server) = api(vec![
        (200, message("session_b", "run the tests")),
        (200, serde_json::json!({"command": {"status": "done"}})),
    ])
    .await;
    let host = FakeHost {
        live: vec![live("session_a", false), live("session_b", true)],
        ..Default::default()
    };
    let ran = run_local_once(
        &reqwest::Client::new(),
        &base,
        "fixture-key",
        "laptop",
        &host,
    )
    .await
    .unwrap();
    assert!(ran);
    assert_eq!(
        *host.delivered.lock().unwrap(),
        vec![("session_b".to_string(), "run the tests".to_string())]
    );
    let requests = server.await.unwrap();
    assert_eq!(
        requests[0].line,
        "POST /mobile/commands/claim-local HTTP/1.1"
    );
    assert!(requests[0].auth.ends_with("Bearer fixture-key"));
    assert_eq!(
        requests[0].body,
        serde_json::json!({"machine": "laptop", "supports_attachment_refs": true, "supports_images": true, "sessions": [
            {"session_id": "session_b", "busy": true},
            {"session_id": "session_a", "busy": false}]})
    );
    assert_eq!(
        requests[1].line,
        "POST /mobile/commands/cmd-1/complete HTTP/1.1"
    );
    assert_eq!(
        requests[1].body,
        serde_json::json!({"status": "done", "session_id": "session_b"})
    );
}

#[tokio::test]
async fn opted_in_actions_complete_with_the_new_session_and_never_deliver_a_prompt() {
    use serde_json::json;
    for (kind, expected) in [
        ("local_repo", LocalSessionAction::Repo),
        ("local_home", LocalSessionAction::Home),
        ("local_fork", LocalSessionAction::Fork),
    ] {
        let command = json!({"command": {
            "command_id":"cmd-1", "kind":kind, "session_id":"source", "text":"", "images":[],
            "target":"local", "status":"running", "result_session_id":null, "error":null,
            "created_at":"2026-12-19T00:00:00Z", "claimed_at":"2026-12-19T00:00:01Z", "finished_at":null
        }});
        let (base, server) = api(vec![(200, command), (200, json!({}))]).await;
        let host = FakeHost {
            live: vec![live("source", true)],
            result_id: Some("new-session"),
            ..Default::default()
        };
        assert!(
            run_local_once(&reqwest::Client::new(), &base, "k", "desk", &host)
                .await
                .unwrap()
        );
        let requests = server.await.unwrap();
        assert_eq!(requests[0].body["supports_session_actions"], true);
        assert_eq!(
            requests[1].body,
            json!({"status":"done", "session_id":"new-session"})
        );
        assert_eq!(
            *host.created.lock().unwrap(),
            vec![("source".into(), expected)]
        );
        assert!(host.delivered.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn fresh_session_is_exact_optional_and_only_for_new_repo_or_home() -> Result<()> {
    use crate::mobile_runner::MobileRuntime::{Local, Serverless};
    use jcode_env::EnvVarGuard;
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture-key");
    let client = reqwest::Client::builder().no_proxy().build()?;
    let enabled = mobile_sync::MobileSyncState {
        enabled: true,
        ..Default::default()
    };
    for case in [
        "repo",
        "home",
        "fork",
        "message",
        "reused",
        "missing",
        "account",
        "endpoint",
        "disabled",
        "generation",
        "rejected",
    ] {
        mobile_sync::save_state(&enabled)?;
        mobile_sync::set_phone_messages_off(false)?;
        let generation = enabled_generation();
        assert!(generation.is_some());
        let kind = match case {
            "home" => "local_home",
            "fork" => "local_fork",
            "message" => "message",
            _ => "local_repo",
        };
        let command = json!({"command": {"command_id":"create", "kind":kind,
            "session_id":"source", "target":"local", "status":"running", "images":[],
            "text":if case == "message" { "prompt" } else { "" }}});
        let status = if case == "rejected" { 400 } else { 200 };
        let (base, server) = api(vec![(200, command), (status, json!({}))]).await;
        let _base = EnvVarGuard::set(
            "JCODE_API_BASE",
            if case == "endpoint" {
                "http://127.0.0.1:1"
            } else {
                &base
            },
        );
        let key = if case == "account" {
            "other-key"
        } else {
            "fixture-key"
        };
        match case {
            "disabled" => {
                mobile_sync::set_phone_messages_off(true)?;
            }
            "generation" => {
                mobile_sync::save_state(&Default::default())?;
                mobile_sync::save_state(&enabled)?;
            }
            _ => {}
        }
        let runtime = if case == "home" { Serverless } else { Local };
        let context = LiveSessionContext::new(
            Some(runtime),
            Some("desk".into()),
            None,
            Some("child-model".into()),
            None,
            Some("private@example.com".into()),
        )
        .unwrap();
        let cwd = format!("/a{}", "🌲".repeat(499)); // Exactly 1000 UTF-16 units.
        let host = FakeHost {
            live: vec![live("source", true)],
            result_id: Some(if case == "reused" { "source" } else { "child" }),
            fresh: Mutex::new((case != "missing").then(|| FreshSession {
                cwd: cwd.clone(),
                context,
            })),
            ..Default::default()
        };
        let result = poll_generation(&client, &base, key, "desk", &host, generation).await;
        if case == "rejected" {
            // No retry with a bare completion after the first POST failed.
            assert_eq!(
                result
                    .unwrap_err()
                    .downcast_ref::<reqwest::Error>()
                    .unwrap()
                    .status(),
                Some(reqwest::StatusCode::BAD_REQUEST)
            );
        } else {
            assert!(result?);
        }
        let requests = server.await?;
        assert_eq!(requests[0].body["machine"], "desk");
        assert_eq!(
            requests[1].line,
            "POST /mobile/commands/create/complete HTTP/1.1"
        );
        let body = &requests[1].body;
        if matches!(case, "fork" | "message" | "reused") {
            assert!(
                host.fresh.lock().unwrap().is_some(),
                "unexpected probe: {case}"
            );
        }
        match case {
            "repo" | "home" | "rejected" => assert_eq!(
                *body,
                json!({
                    "status":"done", "session_id":"child", "fresh_session": {
                        "session_id":"child", "machine":"desk", "cwd":cwd, "busy":false,
                        "context":{"runtime":runtime,"execution_machine":"desk","model":"child-model"},
                        "supports_images":true,"supports_attachment_refs":true,"supports_session_actions":true
                    }
                })
            ),
            "reused" => assert_eq!(
                *body,
                json!({"status":"failed", "error":"this computer did not create a new session"})
            ),
            "message" => assert_eq!(*body, json!({"status":"done", "session_id":"source"})),
            _ => assert_eq!(
                *body,
                json!({"status":"done", "session_id":"child"}),
                "{case}"
            ),
        }
    }
    Ok(())
}

#[test]
fn fresh_session_never_truncates_or_leaks_on_failure() {
    use crate::mobile_runner::MobileRuntime::Local;
    use serde_json::json;
    let client = reqwest::Client::new();
    let body = |fresh: &FreshSession, outcome: Result<String>| {
        let request = super::super::completion_request(
            &client,
            "https://example.invalid",
            "key",
            "cmd",
            &outcome,
            Some(("desk", fresh)),
        )
        .build()
        .unwrap();
        serde_json::from_slice::<serde_json::Value>(request.body().unwrap().as_bytes().unwrap())
            .unwrap()
    };
    let mut fresh = FreshSession {
        context: LiveSessionContext::new(
            Some(Local),
            None,
            None,
            Some("private-model".into()),
            None,
            None,
        )
        .unwrap(),
        cwd: "/private".into(),
    };
    assert_eq!(
        body(&fresh, Err(anyhow::anyhow!("failed"))),
        json!({"error":"failed","status":"failed"})
    );
    let bare = json!({"session_id":"child", "status":"done"});
    for path in [
        String::new(),
        "/a\0b".into(),
        format!("/{}", "🌲".repeat(500)),
    ] {
        fresh.cwd = path;
        assert_eq!(body(&fresh, Ok("child".into())), bare);
    }
    fresh.cwd = "/private".into();
    fresh.context =
        LiveSessionContext::new(None, None, None, Some("private-model".into()), None, None)
            .unwrap();
    assert_eq!(body(&fresh, Ok("child".into())), bare);
}

#[tokio::test]
async fn blank_phone_child_rechecks_presence_after_initial_upload() -> Result<()> {
    use jcode_env::EnvVarGuard;
    use serde_json::json;

    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let (base, server) = api(vec![
        (
            200,
            json!({"command":{"command_id":"create", "kind":"local_home",
            "session_id":"source", "text":"", "images":[]}}),
        ),
        (200, json!({})),
        (200, json!({"command":null})),
        (200, json!({})),
        (200, json!({"command":null})),
    ])
    .await;
    let _base = EnvVarGuard::set("JCODE_API_BASE", &base);
    let _key = EnvVarGuard::set("JCODE_API_KEY", "fixture-key");
    assert_eq!(crate::subscription_api::configured_api_base(), base);
    mobile_sync::save_state(&mobile_sync::MobileSyncState {
        enabled: true,
        ..Default::default()
    })?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let (_commands, mut wakeups) = events::test_channel();
    let mut host = FakeHost {
        live: vec![live("source", false)],
        result_id: Some("child"),
        ..Default::default()
    };
    let mut child = crate::session::Session::create_with_id("child".into(), None, None);
    child.created_from_phone = true;
    child.is_debug = false;
    child.save_prepared()?;
    assert!(run_local_once(&client, &base, "fixture-key", "desk", &host).await?);
    host.live.push(live("child", false));
    // The immediate post-completion claim only updates existing rows. The
    // child is already live here, but its row does not exist until sync.
    assert!(!run_local_once(&client, &base, "fixture-key", "desk", &host).await?);
    let start = tokio::time::Instant::now();
    let upload = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let report = mobile_sync::sync_once(&client).await.unwrap();
        assert_eq!(report.sessions_uploaded, 1);
        assert_eq!(report.messages_uploaded, 0);
        start.elapsed()
    };
    let reclaim = async {
        wait_for_claim(&mut wakeups, POLL_INTERVAL).await;
        assert!(
            !run_local_once(&client, &base, "fixture-key", "desk", &host)
                .await
                .unwrap()
        );
        start.elapsed()
    };
    let (uploaded, elapsed) = tokio::join!(upload, reclaim);
    let seen = server.await?;
    assert_eq!(seen[1].body, json!({"status":"done", "session_id":"child"}));
    assert_eq!(seen[3].line, "POST /mobile/sessions/child HTTP/1.1");
    assert_eq!(seen[3].body["messages"], json!([]));
    for claim in [&seen[2], &seen[4]] {
        assert_eq!(claim.line, "POST /mobile/commands/claim-local HTTP/1.1");
        assert_eq!(claim.body["sessions"][0]["session_id"], "child");
    }
    eprintln!("Loopback blank child: uploaded at {uploaded:?}, presence rechecked at {elapsed:?}");
    assert!(elapsed < uploaded + Duration::from_secs(1));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn local_upload_hints_coalesce_without_bypassing_error_backoff() {
    let _lock = crate::storage::lock_test_env();
    let (commands, mut wakeups) = events::test_channel();
    for _ in 0..32 {
        mobile_sync::LOCAL_PHONE_SESSION_UPLOADED.notify_one();
    }
    let start = tokio::time::Instant::now();
    let backoff = Duration::from_secs(20);
    wait_for_claim(&mut wakeups, backoff).await;
    assert_eq!(start.elapsed(), backoff);
    // The backoff neither consumed the hint nor turned the burst into a loop.
    wait_for_claim(&mut wakeups, POLL_INTERVAL).await;
    assert_eq!(start.elapsed(), backoff);
    wait_for_claim(&mut wakeups, POLL_INTERVAL).await;
    assert_eq!(start.elapsed(), backoff + POLL_INTERVAL);
    commands.send(1).unwrap();
    wait_for_claim(&mut wakeups, POLL_INTERVAL).await;
    assert_eq!(
        start.elapsed(),
        backoff + POLL_INTERVAL,
        "command hint lost"
    );
}

#[tokio::test]
async fn session_actions_reject_payloads_unreported_sources_unknown_kinds_and_reused_ids() {
    use serde_json::json;
    let client = reqwest::Client::new();
    for (patch, result_id, invoked) in [
        (json!({}), None, false),
        (json!({"text":" "}), Some("new"), false),
        (json!({"text":"private"}), Some("new"), false),
        (json!({"images":[{"data":"private"}]}), Some("new"), false),
        (json!({"cwd":"/private"}), Some("new"), false),
        (json!({"target":"cloud"}), Some("new"), false),
        (json!({"kind":"create"}), Some("new"), false),
        (json!({"session_id":"session_090"}), Some("new"), false),
        (json!({"session_id":null}), Some("new"), false),
        (json!({}), Some("session_000"), true),
        (json!({}), Some("bad/id"), true),
    ] {
        let mut command = json!({"command_id":"cmd-1", "kind":"local_repo", "session_id":"session_000", "text":"", "images":[]});
        command
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let (base, server) = api(vec![(200, json!({"command":command})), (200, json!({}))]).await;
        let host = FakeHost {
            live: (0..=MAX_REPORTED_SESSIONS)
                .map(|i| live(&format!("session_{i:03}"), false))
                .collect(),
            result_id,
            ..Default::default()
        };
        assert!(
            run_local_once(&client, &base, "k", "desk", &host)
                .await
                .unwrap()
        );
        let requests = server.await.unwrap();
        assert_eq!(
            requests[0].body.get("supports_session_actions").is_some(),
            result_id.is_some()
        );
        assert_eq!(requests[1].body["status"], "failed");
        assert!(!requests[1].body.to_string().contains("private"));
        assert_eq!(!host.created.lock().unwrap().is_empty(), invoked);
        assert!(host.delivered.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn idle_heartbeat_claims_nothing_and_no_live_sessions_means_no_request() {
    let (base, server) = api(vec![(200, serde_json::json!({"command": null}))]).await;
    let host = FakeHost {
        live: vec![live("session_a", false)],
        ..Default::default()
    };
    let client = reqwest::Client::new();
    assert!(
        !run_local_once(&client, &base, "k", "laptop", &host)
            .await
            .unwrap()
    );
    assert_eq!(server.await.unwrap().len(), 1);
    assert!(host.delivered.lock().unwrap().is_empty());
    assert_eq!(host.usage_reads.load(Ordering::Relaxed), 0);

    // An unroutable base proves no request is attempted without live sessions.
    let nothing = FakeHost::default();
    assert!(
        !run_local_once(&client, "http://127.0.0.1:1", "k", "laptop", &nothing)
            .await
            .unwrap()
    );
    assert_eq!(nothing.usage_reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn failed_delivery_is_reported_instead_of_dropped() {
    let (base, server) = api(vec![
        (200, message("session_a", "hello")),
        (200, serde_json::json!({"command": {"status": "failed"}})),
    ])
    .await;
    let host = FakeHost {
        live: vec![live("session_a", false)],
        fail: Some("that session cannot take a message right now"),
        ..Default::default()
    };
    assert!(
        run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host)
            .await
            .unwrap()
    );
    let requests = server.await.unwrap();
    assert_eq!(
        requests[1].body,
        serde_json::json!({"status": "failed", "error": "that session cannot take a message right now"})
    );
}

#[tokio::test]
async fn attachment_validation_and_unsupported_host_fail_explicitly_without_text_delivery() {
    for (media_type, data, expected) in [
        (
            "image/png",
            "aGk=",
            "does not support photo or video messages",
        ),
        ("image/png", "bad base64", "invalid image base64"),
        ("video/mp4", "aGk=", "Invalid video"),
        (
            "video/webm",
            "GkXfow==",
            "does not support photo or video messages",
        ),
    ] {
        let mut command = message("session_a", "look at this");
        command["command"]["images"] =
            serde_json::json!([{ "media_type":media_type, "data":data }]);
        let (base, server) = api(vec![(200, command), (200, serde_json::json!({}))]).await;
        let host = FakeHost {
            live: vec![live("session_a", false)],
            ..Default::default()
        };
        assert!(
            run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host)
                .await
                .unwrap()
        );
        assert!(host.delivered.lock().unwrap().is_empty());
        let requests = server.await.unwrap();
        assert_eq!(requests[1].body["status"], "failed");
        assert!(
            requests[1].body["error"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
        assert!(!requests[1].body["error"].as_str().unwrap().contains(data));
    }
}

#[tokio::test]
async fn refuses_commands_for_other_sessions_and_other_kinds() {
    for (command, expected) in [
        (
            message("session_elsewhere", "hello"),
            "that session is not running on this computer",
        ),
        (
            serde_json::json!({"command": {"command_id": "cmd-1", "kind": "create", "text": "new"}}),
            "this computer only accepts messages for running sessions",
        ),
        (message("session_a", "   "), "empty message"),
    ] {
        let (base, server) = api(vec![(200, command), (200, serde_json::json!({}))]).await;
        let host = FakeHost {
            live: vec![live("session_a", false)],
            ..Default::default()
        };
        assert!(
            run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host)
                .await
                .unwrap()
        );
        assert!(host.delivered.lock().unwrap().is_empty());
        let requests = server.await.unwrap();
        assert_eq!(
            requests[1].body,
            serde_json::json!({"status": "failed", "error": expected})
        );
    }
}

#[tokio::test]
async fn api_errors_surface_without_delivering() {
    let (base, server) = api(vec![(
        402,
        serde_json::json!({"error": {"code": "subscription_required"}}),
    )])
    .await;
    let host = FakeHost {
        live: vec![live("session_a", false)],
        ..Default::default()
    };
    let error = run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("402"));
    server.await.unwrap();
    assert!(host.delivered.lock().unwrap().is_empty());
}

#[test]
fn report_keeps_busy_sessions_under_the_cap_and_drops_invalid_ids() {
    let mut sessions: Vec<_> = (0..120)
        .map(|i| live(&format!("session_{i:03}"), false))
        .collect();
    sessions.push(live("session_busy", true));
    sessions.push(live("session_busy", true));
    sessions.push(live("session_busy", false));
    sessions.push(live("bad id", true));
    let reported = report(sessions);
    assert_eq!(reported.len(), MAX_REPORTED_SESSIONS);
    assert_eq!(reported[0], live("session_busy", true));
    assert_eq!(
        reported
            .iter()
            .filter(|s| s.session_id == "session_busy")
            .count(),
        1
    );
    assert!(reported.iter().all(|s| s.session_id != "bad id"));
}

/// Serves one claim, the raw attachment, then the completion.
async fn deliver_reference(status: u16, clip: Vec<u8>) -> (Result<bool>, FakeHost, Vec<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut claim = message("session_a", "watch this");
        claim["command"]["images"] = serde_json::json!([{
            "media_type": "video/mp4",
            "attachment_id": "0f0e0d0c-0b0a-4908-8706-050403020100"
        }]);
        let replies = [
            (200, claim.to_string().into_bytes()),
            (status, clip),
            (200, b"{}".to_vec()),
        ];
        let mut lines = Vec::new();
        for (status, body) in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            loop {
                let mut chunk = [0u8; 4096];
                let n = socket.read(&mut chunk).await.unwrap();
                raw.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&raw).to_ascii_lowercase();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    if raw.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            lines.push(String::from_utf8_lossy(&raw).into_owned());
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            // An oversize reply is abandoned by the client partway through.
            let _ = socket.write_all(&body).await;
        }
        lines
    });
    let host = FakeHost {
        live: vec![live("session_a", false)],
        accepts_images: true,
        ..Default::default()
    };
    let result = run_local_once(&reqwest::Client::new(), &base, "k", "laptop", &host).await;
    (result, host, server.await.unwrap())
}

#[tokio::test]
async fn referenced_video_is_downloaded_whole_before_delivery() {
    let mut clip = vec![7u8; crate::message::video::MAX_BYTES];
    clip[4..8].copy_from_slice(b"ftyp");
    let (result, host, requests) = deliver_reference(200, clip.clone()).await;
    assert!(result.unwrap());
    assert!(
        requests[1]
            .starts_with("GET /mobile/commands/attachments/0f0e0d0c-0b0a-4908-8706-050403020100 ")
    );
    assert!(requests[1].contains("Bearer k"));
    assert!(requests[2].contains("\"status\":\"done\""));
    use base64::Engine;
    let images = host.images.lock().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].0, "video/mp4");
    assert!(
        base64::engine::general_purpose::STANDARD
            .decode(&images[0].1)
            .unwrap()
            == clip
    );
}

#[tokio::test]
async fn missing_oversize_or_mislabeled_reference_fails_without_a_text_only_prompt() {
    let mut oversize = vec![0u8; crate::message::video::MAX_BYTES + 1];
    oversize[4..8].copy_from_slice(b"ftyp");
    for (status, body) in [
        (404, vec![]),
        (200, oversize),
        (200, b"not a video".to_vec()),
    ] {
        let (result, host, requests) = deliver_reference(status, body).await;
        assert!(result.unwrap());
        assert!(host.delivered.lock().unwrap().is_empty());
        assert!(requests[2].contains("\"status\":\"failed\""));
    }
}
