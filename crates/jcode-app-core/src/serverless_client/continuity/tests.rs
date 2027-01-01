//! An isolated desktop home and loopback peer. Receipt tests answer only exact
//! authenticated GETs. No production endpoint, worker, account or inference.
use super::*;
use crate::auth::test_sandbox::AuthTestSandbox;
use crate::message::{ContentBlock, Message, Role, ToolCall};
use crate::serverless_client::SERVERLESS_GRANT_ENV;
use jcode_env::EnvVarGuard;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[path = "long_gap_tests.rs"]
mod long_gap;
#[path = "relay_reload_tests.rs"]
pub(crate) mod relay_reload;

pub(crate) const SID: &str = "session_desktop_reopen";
const TENANT: &str = "desktop-fixture";
pub(crate) const GRANT: &str = "desktop-fixture:anthropic:4102444800.fixture";
pub(crate) const FIRST: &str = "00000000-1111-4222-8333-444444444440";
pub(crate) const SECOND: &str = "00000000-1111-4222-8333-444444444441";
const THIRD: &str = "00000000-1111-4222-8333-444444444442";

pub(crate) fn bound_mobile_command(session: &str) -> Option<uuid::Uuid> {
    Tracking::current()?.mobile_command(session)
}

pub(crate) struct Fixture {
    listener: TcpListener,
    url: String,
    _env: Vec<EnvVarGuard>,
    _sandbox: AuthTestSandbox,
}

impl Fixture {
    pub(crate) async fn new() -> Result<Self> {
        let sandbox = AuthTestSandbox::new()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let env = vec![
            EnvVarGuard::set("JCODE_TEST_SESSION", "1"),
            EnvVarGuard::set("JCODE_RUNTIME_DIR", sandbox.root().join("runtime")),
            EnvVarGuard::set(SERVERLESS_URL_ENV, &url),
            EnvVarGuard::set(SERVERLESS_GRANT_ENV, GRANT),
            EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "anthropic"),
            EnvVarGuard::set(SERVERLESS_TENANT_ENV, TENANT),
            EnvVarGuard::remove(mobile_relay::READ_ONLY),
            EnvVarGuard::remove("JCODE_MOBILE_EXECUTION"),
        ];
        Ok(Self {
            listener,
            url,
            _env: env,
            _sandbox: sandbox,
        })
    }

    pub(crate) fn pending(&self) -> Result<Session> {
        let mut session = Session::create_with_id(SID.to_owned(), None, None);
        session.provider_key = Some("serverless".into());
        session.working_dir = Some(self._sandbox.root().display().to_string());
        session.add_message(Role::User, Message::user("private desktop input").content);
        session.save()?;
        seed_pending_for_test(&session, FIRST)?;
        Ok(session)
    }

    fn open(&self, session: &Session) -> Result<Recovery> {
        Recovery::open(session, "serverless")?.context("expected a witnessed session")
    }

    pub(crate) async fn request(&self) -> Result<(BufReader<tokio::net::TcpStream>, String)> {
        let (socket, _) = self.listener.accept().await?;
        let mut reader = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            ensure!(reader.read_line(&mut headers).await? > 0);
        }
        Ok((reader, headers))
    }

    pub(crate) async fn respond(&self, suffix: &str, status: &str, bytes: &str) -> Result<()> {
        let (reader, headers) = self.request().await?;
        assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}{suffix} HTTP/1.1\r\n")));
        assert!(
            headers
                .lines()
                .any(|line| line.eq_ignore_ascii_case(&format!(
                    "{}: {GRANT}",
                    jcode_serverless::auth_proxy::GRANT_HEADER
                )))
        );
        assert!(!headers.to_ascii_lowercase().contains("authorization:"));
        Self::reply(reader, status, bytes).await
    }

    pub(crate) async fn reply(
        mut reader: BufReader<tokio::net::TcpStream>,
        status: &str,
        bytes: &str,
    ) -> Result<()> {
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bytes}",
            bytes.len()
        );
        reader.get_mut().write_all(response.as_bytes()).await?;
        Ok(())
    }

    async fn check(&self, recovery: &Recovery, body: Value) -> Result<Check> {
        self.exchange(recovery, "200 OK", &body.to_string(), None)
            .await
    }

    async fn exchange(
        &self,
        recovery: &Recovery,
        status: &str,
        body: &str,
        legacy: Option<Value>,
    ) -> Result<Check> {
        let serve = async {
            self.respond("/continuity", status, body).await?;
            if let Some(receipt) = legacy {
                self.respond(
                    &format!("/turns/{FIRST}/result"),
                    "200 OK",
                    &receipt.to_string(),
                )
                .await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (peer, result) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(serve, recovery.check())
        })
        .await
        .expect("unexpected request, retry or downgrade");
        peer?;
        result
    }
}

pub(crate) fn snapshot(state: &str, commits: &[(&str, bool)]) -> Value {
    let commits: Vec<_> = commits
        .iter()
        .map(|(id, mobile)| {
            json!({
                "turn_id":id,"mobile":mobile,"prompt":"same prompt","response":"same reply"
            })
        })
        .collect();
    let revision = commits.last().map(|v| v["turn_id"].clone());
    json!({"session_id":SID,"tenant_id":TENANT,"provider":"anthropic","state":state,
           "committed":commits,"revision":revision})
}

pub(crate) fn blocked(reason: &str, id: Option<&str>) -> Value {
    let mut body = snapshot("blocked", &[]);
    body["reason"] = reason.into();
    body["failed_turn_id"] = json!(id);
    body
}

#[tokio::test]
async fn stopping_during_connect_does_not_strand_the_next_desktop_message() -> Result<()> {
    use tokio::io::AsyncReadExt;

    let f = Fixture::new().await?;
    let url = format!("https://{}", f.listener.local_addr()?);
    let _url = EnvVarGuard::set(SERVERLESS_URL_ENV, &url);
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    let permit = admit(&session, "serverless")?;
    session.add_message(Role::User, Message::user("stop before delivery").content);
    session.save()?;
    {
        let tracking = Tracking::new(&session, "serverless", permit.as_ref())?;
        let input = tracking.0.as_ref().unwrap();
        let post = reqwest::Client::builder().no_proxy().build()?.post(&url);
        let (post, _body) = input.submit(post, FIRST, &json!({"prompt":"stop before delivery"}))?;
        // Read a real ClientHello but never complete TLS. This is where Esc
        // drops the provider future, with a witness but no possible delivery.
        let handshake = async {
            let (mut peer, _) = f.listener.accept().await?;
            assert_eq!(peer.read_u8().await?, 0x16);
            Ok::<_, std::io::Error>(peer)
        };
        let _peer = tokio::select! {
            peer = tokio::time::timeout(Duration::from_secs(3), handshake) => peer??,
            result = post.send() => panic!("unexpected early result: {result:?}"),
        };
    }
    drop(permit);
    assert!(admit(&session, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn abandoned_http_driver_and_transport_cannot_both_claim_the_body() -> Result<()> {
    use tokio::io::AsyncReadExt;

    let f = Fixture::new().await?;
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    let permit = admit(&session, "serverless")?;
    session.add_message(Role::User, Message::user("private input").content);
    session.save()?;
    let tracking = Tracking::new(&session, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    let client = reqwest::Client::builder().no_proxy().build()?;
    let request = json!({"prompt":"private input"});
    let bytes = serde_json::to_vec(&request)?;

    // A detached driver that polls after revocation cannot deliver the old
    // prompt, even after a newer submission has taken over the same cursor.
    let (old, guard) = input.submit(client.post(&f.url), FIRST, &request)?;
    assert!(input.pending(FIRST));
    drop(guard);
    assert!(!input.pending(FIRST));
    let (fresh, guard) = input.submit(client.post(&f.url), SECOND, &request)?;
    let abandoned = async {
        let (mut socket, _) = f.listener.accept().await?;
        let mut received = Vec::new();
        socket.read_to_end(&mut received).await?;
        assert!(!received.windows(bytes.len()).any(|window| window == bytes));
        Ok::<_, std::io::Error>(())
    };
    let (peer, result) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(abandoned, old.send())
    })
    .await?;
    peer?;
    assert!(result.is_err());
    assert!(input.pending(SECOND));

    // Conversely, Stop after possible delivery must not retire the witness,
    // even if not one response byte has arrived.
    let delivered = async {
        let mut peer = BufReader::new(f.listener.accept().await?.0);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            ensure!(peer.read_line(&mut headers).await? > 0);
        }
        let mut body = vec![0; bytes.len()];
        peer.read_exact(&mut body).await?;
        assert_eq!(body, bytes);
        Ok::<_, anyhow::Error>(peer)
    };
    let _peer = tokio::select! {
        peer = tokio::time::timeout(Duration::from_secs(3), delivered) => peer??,
        result = fresh.send() => panic!("unexpected response: {result:?}"),
    };
    drop(guard);
    assert!(input.pending(SECOND));
    drop((tracking, permit));
    assert!(admit(&session, "serverless").is_err());
    Ok(())
}

#[tokio::test]
async fn exact_chain_reopens_once_after_local_crash_and_sends_only_the_last_revision() -> Result<()>
{
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    assert!(f.open(&session).is_err());
    assert!(admit(&session, "serverless").is_err());
    let mut running = snapshot("active", &[]);
    running["active_turn_id"] = FIRST.into();
    let checked = f.check(&recovery, running).await?;
    let result = recovery.apply(&mut session, checked)?;
    assert!(result.active && !result.changed && result.warning.is_none());
    drop(recovery);
    assert!(admit(&session, "serverless").is_err());
    let before = std::fs::read_to_string(path(SID)?)?;
    for secret in [TENANT, GRANT, &f.url, "private desktop input", "same reply"] {
        assert!(!before.contains(secret));
    }
    let mut recovery = f.open(&session)?;
    let body = snapshot("ready", &[(FIRST, false), (SECOND, true), (THIRD, true)]);
    let checked = f.check(&recovery, body.clone()).await?;
    assert!(recovery.apply(&mut session, checked)?.changed);
    assert_eq!(session.messages.len(), 6);
    assert_eq!(session.messages[1].id, reply_id(FIRST));
    assert_eq!(session.messages[3].id, reply_id(SECOND));
    assert_eq!(session.messages[5].id, reply_id(THIRD));
    assert!(verified_history_refresh(
        SID,
        recovery.refresh_witness().unwrap()
    ));
    drop(recovery);
    // Crash between session save and cursor advancement. Equality by text
    // would either duplicate the answer or collapse the distinct mobile pairs.
    std::fs::write(path(SID)?, before)?;
    let mut restored = Session::load(SID)?;
    let mut recovery = f.open(&restored)?;
    let checked = f.check(&recovery, body).await?;
    assert!(!recovery.apply(&mut restored, checked)?.changed);
    assert_eq!(restored.messages.len(), 6);
    drop(recovery);
    let permit = admit(&restored, "serverless")?;
    restored.add_message(Role::User, Message::user("new desktop prompt").content);
    restored.save()?;
    let tracking = Tracking::new(&restored, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    input.validate(SID, &f.url, GRANT)?;
    assert!(input.require_revision_support(false).is_err());
    let post = input
        .record_submission(
            reqwest::Client::new().post(&f.url),
            &uuid::Uuid::new_v4().to_string(),
        )?
        .build()?;
    assert_eq!(post.headers()[REVISION], THIRD);
    drop(permit);
    assert!(
        f.open(&restored).is_err(),
        "the provider still owns its write lease"
    );
    drop(tracking);
    assert!(
        admit(&restored, "serverless").is_err(),
        "abandoned POST stays fenced"
    );
    Ok(())
}

#[tokio::test]
async fn legacy_lookup_is_get_only_exact_and_never_a_downgrade_from_a_chain() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let reply = json!({"turn_id":FIRST,"session_id":SID,"response":"legacy answer"});
    for (key, value) in [
        ("turn_id", SECOND),
        ("session_id", "session_other"),
        ("handoff", THIRD),
    ] {
        let mut wrong = reply.clone();
        wrong[key] = value.into();
        assert!(
            f.exchange(&recovery, "404 Not Found", "", Some(wrong))
                .await
                .is_err()
        );
    }
    assert!(
        f.exchange(&recovery, "403 Forbidden", "denied", None)
            .await
            .is_err()
    );
    let check = f
        .exchange(&recovery, "404 Not Found", "", Some(reply))
        .await?;
    assert!(recovery.apply(&mut session, check)?.changed);
    assert_eq!(session.messages.last().unwrap().id, reply_id(FIRST));
    drop(recovery);
    assert!(Recovery::open(&session, "serverless")?.is_none());
    assert!(admit(&session, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn wrong_scope_inconsistent_receipts_or_foreign_turns_cannot_patch_local_history()
-> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let original = std::fs::read(path(SID)?)?;
    for key in [SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV] {
        let _env = EnvVarGuard::set(key, "wrong");
        assert!(f.open(&session).is_err());
        assert!(admit(&session, "serverless").is_err());
    }
    let mut recovery = f.open(&session)?;
    let valid = snapshot("ready", &[(FIRST, false)]);
    let check = f.check(&recovery, valid.clone()).await?;
    {
        let _other = EnvVarGuard::set(SERVERLESS_TENANT_ENV, "other");
        assert!(recovery.apply(&mut session, check).is_err());
    }
    for (key, value) in [
        ("tenant_id", "other"),
        ("session_id", "session_else"),
        ("revision", SECOND),
        ("state", "active"),
        ("failed_turn_id", THIRD),
        ("handoff", THIRD),
    ] {
        let mut changed = valid.clone();
        changed[key] = value.into();
        assert!(f.check(&recovery, changed).await.is_err(), "accepted {key}");
    }
    for body in [
        snapshot("ready", &[(SECOND, false)]),
        snapshot("ready", &[(FIRST, false), (FIRST, true)]),
        blocked("failed", Some(SECOND)),
        blocked("unknown_outcome", None),
    ] {
        assert!(f.check(&recovery, body).await.is_err());
    }
    for rows in [
        vec![(FIRST, true)],
        vec![(FIRST, false), (SECOND, true), (THIRD, false)],
    ] {
        let check = f.check(&recovery, snapshot("ready", &rows)).await?;
        assert!(recovery.apply(&mut session, check).is_err());
    }
    assert_eq!(std::fs::read(path(SID)?)?, original);
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    Ok(())
}

#[tokio::test]
async fn interrupted_is_neither_active_nor_permission_to_send_but_exact_failure_releases()
-> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    for reason in ["handoff", "interrupted"] {
        let mut recovery = f.open(&session)?;
        let check = f.check(&recovery, blocked(reason, None)).await?;
        let result = recovery.apply(&mut session, check)?;
        assert!(!result.active && !result.changed && result.warning == Some(Warning::Interrupted));
        drop(recovery);
        assert!(unknown_turn_code(SID).is_none());
        assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
        assert!(admit(&session, "serverless").is_err());
    }
    let mut recovery = f.open(&session)?;
    let check = f.check(&recovery, blocked("failed", Some(FIRST))).await?;
    let result = recovery.apply(&mut session, check)?;
    assert!(result.warning == Some(Warning::Failed) && !result.active && !result.changed);
    drop(recovery);
    assert_eq!(session.messages.len(), 1);
    assert!(admit(&session, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn stopped_submission_requires_its_exact_failure_and_unchanged_revision() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let stale = StoppedSubmission::capture(SID).unwrap();
    let check = f
        .check(&recovery, snapshot("ready", &[(FIRST, false)]))
        .await?;
    recovery.apply(&mut session, check)?;
    drop(recovery);
    assert!(StoppedSubmission::capture(SID).is_none());

    session.add_message(Role::User, Message::user("stopped input").content);
    session.save()?;
    seed_pending_for_test(&session, SECOND)?;
    let saved = std::fs::read(path(SID)?)?;
    let mut recovery = f.open(&session)?;
    // A hint from before the previous commit cannot even start a GET.
    assert!(recovery.confirm_pending(None, Some(stale)).await.is_err());
    assert!(recovery.confirm_pending(None, None).await.is_err());
    assert!(recovery.confirm_pending(Some(FIRST), None).await.is_err());
    {
        let _no_grant = EnvVarGuard::remove(SERVERLESS_GRANT_ENV);
        let _no_tenant = EnvVarGuard::remove(SERVERLESS_TENANT_ENV);
        assert_eq!(pending_turn_id(SID).as_deref(), Some(SECOND));
        assert!(pending_turn_id("session_other").is_none());
    }
    let stopped = || StoppedSubmission::capture(SID).unwrap();
    let mut failed = snapshot("blocked", &[(FIRST, false)]);
    failed["reason"] = "failed".into();
    failed["failed_turn_id"] = SECOND.into();
    let mut later = snapshot("blocked", &[(FIRST, false), (SECOND, false)]);
    later["reason"] = "failed".into();
    later["failed_turn_id"] = THIRD.into();
    let mut divergent = Session::load(SID)?;
    divergent.messages[1].id = "other-local-tip".into();
    let check = f.check(&recovery, failed.clone()).await?;
    assert!(recovery.apply(&mut divergent, check).is_err());
    assert_eq!(std::fs::read(path(SID)?)?, saved);
    // A GET made for the old pending turn cannot clear its replacement.
    let check = f.check(&recovery, failed.clone()).await?;
    let mut replacement = local_cursor(SID).unwrap();
    replacement.pending.as_mut().unwrap().turn_id = THIRD.into();
    replacement.save(SID)?;
    assert!(recovery.apply(&mut session, check).is_err());
    assert_eq!(pending_turn_id(SID).as_deref(), Some(THIRD));
    std::fs::write(path(SID)?, &saved)?;
    for body in [
        blocked("unknown_outcome", Some(SECOND)),
        later,
        blocked("interrupted", None),
        blocked("failed", Some(SECOND)), // Missing the previously confirmed revision.
        snapshot("ready", &[(FIRST, false), (SECOND, false)]),
    ] {
        let body = body.to_string();
        let (served, result) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                f.respond("/continuity", "200 OK", &body),
                recovery.confirm_pending(Some(SECOND), None),
            )
        })
        .await?;
        served?;
        assert!(result.is_err());
        assert_eq!(std::fs::read(path(SID)?)?, saved);
    }

    // Fast input can race Stop's independent POST and checkpoint publication.
    let mut active = snapshot("active", &[(FIRST, false)]);
    active["active_turn_id"] = SECOND.into();
    let serve = async {
        f.respond("/continuity", "200 OK", &active.to_string())
            .await?;
        f.respond("/continuity", "409 Conflict", "transitioning")
            .await?;
        f.respond("/continuity", "200 OK", &failed.to_string())
            .await
    };
    let (served, check) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(serve, recovery.confirm_pending(None, Some(stopped())))
    })
    .await?;
    served?;
    assert!(
        recovery
            .apply(&mut session, check.expect("expected failure"))?
            .warning
            == Some(Warning::Failed)
    );
    drop(recovery);
    assert_eq!(session.messages.len(), 3);
    assert!(admit(&session, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn fresh_check_retries_transient_gets_but_not_invalid_or_denied_receipts() -> Result<()> {
    use super::notice::pending;
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let saved = std::fs::read(path(SID)?)?;
    for (status, expected) in [
        ("401 Unauthorized", pending::ACCESS),
        ("403 Forbidden", pending::ACCESS),
        ("200 OK", pending::MISMATCH),
        ("429 Too Many Requests", pending::UNAVAILABLE),
    ] {
        let (served, result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                f.respond("/continuity", status, "{private response body"),
                recovery.confirm_pending(Some(FIRST), None),
            )
        })
        .await?;
        served?;
        assert_eq!(result.err(), Some(expected));
        assert!(crate::serverless_client::pending_check_notice(expected).is_some());
        assert_eq!(std::fs::read(path(SID)?)?, saved);
    }
    // A dropped socket before any response and a transient HTTP failure are
    // both safe to retry. Only the final, matching status can release input.
    let serve = async {
        let (peer, headers) = f.request().await?;
        assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity HTTP/1.1")));
        drop(peer);
        f.respond("/continuity", "503 Service Unavailable", "private body")
            .await?;
        f.respond(
            "/continuity",
            "200 OK",
            &blocked("failed", Some(FIRST)).to_string(),
        )
        .await
    };
    let (served, result) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(serve, recovery.confirm_pending(Some(FIRST), None))
    })
    .await?;
    served?;
    assert!(
        recovery
            .apply(&mut session, result.expect("matching status"))?
            .pending_failed
    );
    Ok(())
}

#[tokio::test]
async fn missing_result_needs_the_original_scope_and_unchanged_submission() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = Session::create_with_id(SID.to_owned(), None, None);
    session.provider_key = Some("serverless".into());
    let permit = admit(&session, "serverless")?;
    session.add_message(Role::User, Message::user("check only").content);
    session.save()?;
    let tracking = Tracking::new(&session, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    let _post = input.record_submission(reqwest::Client::new().post(&f.url), FIRST)?;
    let saved = std::fs::read(path(SID)?)?;
    let exact = blocked("unknown_outcome", Some(FIRST));
    let mut other_revision = snapshot("blocked", &[(SECOND, false)]);
    other_revision["reason"] = "unknown_outcome".into();
    other_revision["failed_turn_id"] = FIRST.into();
    let mut invalid = vec![
        ("403 Forbidden", exact.clone()),
        ("404 Not Found", exact.clone()),
        ("200 OK", blocked("legacy", None)),
        ("200 OK", other_revision),
    ];
    for (field, value) in [
        ("tenant_id", "another-tenant"),
        ("session_id", "session_else"),
        ("provider", "openai"),
        ("failed_turn_id", SECOND),
        ("reason", "failed"),
    ] {
        let mut mismatch = exact.clone();
        mismatch[field] = value.into();
        invalid.push(("200 OK", mismatch));
    }
    let confirm = || input.confirm_tool_loss(&f.url, GRANT, FIRST, "anthropic");
    for (status, body) in invalid {
        let body = body.to_string();
        let (peer, result) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(f.respond("/continuity", status, &body), confirm())
        })
        .await?;
        peer?;
        assert!(result.is_err(), "accepted {status}: {body}");
        assert_eq!(std::fs::read(path(SID)?)?, saved);
    }
    // A previously exact response must not install a fence over a newer send.
    let replace = async {
        f.respond("/continuity", "200 OK", &exact.to_string())
            .await?;
        input.before.submitting(&input.message, SECOND)?.save(SID)
    };
    let (peer, result) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(replace, confirm())
    })
    .await?;
    peer?;
    assert!(result.is_err() && input.pending(SECOND));
    assert!(unknown_turn_code(SID).is_none());

    std::fs::write(path(SID)?, saved)?;
    let body = exact.to_string();
    tokio::time::timeout(Duration::from_secs(3), async {
        tokio::try_join!(f.respond("/continuity", "200 OK", &body), confirm())
    })
    .await??;
    drop((tracking, permit));
    let code = unknown_turn_code(SID).expect("verified terminal result");
    assert!(admit(&session, "serverless").is_err());
    let mut recovery = f.open(&session)?;
    // The stream already recorded a warning. A later receipt check must let
    // an attached desktop redisplay it without changing the challenge.
    let check = f.check(&recovery, exact.clone()).await?;
    assert!(recovery.apply(&mut session, check)?.warning == Some(Warning::Unknown));
    assert!(verified_history_refresh(
        SID,
        recovery.refresh_witness().unwrap()
    ));
    assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));
    let check = f.check(&recovery, exact).await?;
    recovery.acknowledge(&session, check, &code)?;
    drop(recovery);
    assert!(unknown_turn_code(SID).is_none());
    assert!(admit(&session, "serverless")?.is_some());
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    Ok(())
}

#[tokio::test]
async fn unknown_tool_effect_needs_a_stable_local_code_and_new_matching_observation() -> Result<()>
{
    use crate::session::StoredDisplayRole;

    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    // A long hosted turn can checkpoint machine notices between complete
    // tool rounds. They belong to this turn, not a later human submission.
    add_tool_round(&mut session, "tool-1");
    for role in [
        StoredDisplayRole::System,
        StoredDisplayRole::BackgroundTask,
        StoredDisplayRole::FileActivity,
    ] {
        session.add_message_with_display_role(
            Role::User,
            Message::user("notice").content,
            Some(role),
        );
    }
    add_tool_round(&mut session, "tool-2");
    session.save()?;
    let before = serde_json::to_value(&session.messages)?;
    let unknown = blocked("unknown_outcome", Some(FIRST));
    let mut recovery = f.open(&session)?;
    for (role, display, images) in [
        (Role::User, None, vec![]),
        (Role::User, Some(StoredDisplayRole::JarvisUser), vec![]),
        (Role::Assistant, Some(StoredDisplayRole::System), vec![]),
        (
            Role::User,
            Some(StoredDisplayRole::System),
            vec![("image/png".into(), "data".into())],
        ),
    ] {
        let mut divergent = Session::load(SID)?;
        divergent.add_message_with_display_role(
            role,
            Message::user_with_images("notice", images).content,
            display,
        );
        let check = f.check(&recovery, unknown.clone()).await?;
        assert!(recovery.apply(&mut divergent, check).is_err());
        assert!(unknown_turn_code(SID).is_none());
    }
    let check = f.check(&recovery, unknown.clone()).await?;
    let stale = f.check(&recovery, unknown.clone()).await?;
    assert!(recovery.apply(&mut session, check)?.warning == Some(Warning::Unknown));
    let code = unknown_turn_code(SID).unwrap();
    let witness = recovery.refresh_witness().unwrap().to_owned();
    assert!(verified_history_refresh(SID, &witness));
    assert!(unknown_turn_warning(SID).unwrap().contains(&code));
    assert!(unknown_turn_code("session_other").is_none());
    assert!(recovery.acknowledge(&session, stale, &code).is_err());
    drop(recovery);
    assert!(admit(&session, "serverless").is_err());
    let mut recovery = f.open(&session)?;
    let check = f.check(&recovery, unknown.clone()).await?;
    recovery.apply(&mut session, check)?;
    assert_eq!(unknown_turn_code(SID).as_ref(), Some(&code));
    let check = f.check(&recovery, unknown.clone()).await?;
    assert!(recovery.acknowledge(&session, check, "wrong").is_err());
    let check = f.check(&recovery, blocked("failed", Some(FIRST))).await?;
    assert!(recovery.apply(&mut session, check).is_err());
    let check = f.check(&recovery, unknown).await?;
    recovery.acknowledge(&session, check, &code)?;
    assert!(!verified_history_refresh(SID, &witness));
    assert!(unknown_turn_warning(SID).is_none());
    drop(recovery);
    assert!(admit(&session, "serverless")?.is_some());
    assert_eq!(serde_json::to_value(&Session::load(SID)?.messages)?, before);
    Ok(())
}

#[tokio::test]
async fn ownership_change_or_a_newer_journal_during_get_revokes_the_write() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let body = snapshot("ready", &[(FIRST, false)]);
    let check = f.check(&recovery, body.clone()).await?;
    crate::storage::register_active_pid(SID, std::process::id() + 1);
    assert!(recovery.apply(&mut session, check).is_err());
    crate::storage::register_active_pid(SID, std::process::id());
    let check = f.check(&recovery, body).await?;
    let mut successor = Session::load(SID)?;
    successor.add_message(Role::User, Message::user("newer local draft").content);
    successor.save()?;
    assert!(session.relay_storage_changed());
    assert!(recovery.apply(&mut session, check).is_err());
    let saved = Session::load(SID)?;
    assert_eq!(
        crate::session::last_user_prompt(&saved.messages),
        Some("newer local draft")
    );
    assert_eq!(session.messages.len(), 1);
    drop(recovery);
    assert!(admit(&saved, "serverless").is_err());
    Ok(())
}

pub(crate) fn add_tool_round(session: &mut Session, id: &str) {
    let call = ToolCall {
        id: id.into(),
        name: "read".into(),
        input: json!({}),
        intent: None,
        thought_signature: None,
    };
    session.add_message(Role::Assistant, vec![call.to_tool_use_block()]);
    session.add_message(
        Role::User,
        vec![ContentBlock::ToolResult {
            tool_use_id: call.id,
            content: "private tool result".into(),
            is_error: None,
        }],
    );
}

fn interrupted_with_interleaves(f: &Fixture) -> Result<Session> {
    let mut s = Session::create_with_id(SID.to_owned(), None, None);
    s.provider_key = Some("serverless".into());
    let permit = admit(&s, "serverless")?;
    let prompt = s.add_message(Role::User, Message::user("original").content);
    s.model_usage_turn_id = Some(format!("{SID}:{prompt}"));
    s.save()?;
    let tracking = Tracking::new(&s, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    let _post = input.record_submission(reqwest::Client::new().post(&f.url), FIRST)?;
    add_tool_round(&mut s, "before");
    s.add_message(Role::User, Message::user("private caption").content);
    tracking.record_interleave(&s, Some("user"));
    s.save()?;
    s.add_message_with_display_role(
        Role::User,
        Message::user("machine notice").content,
        Some(crate::session::StoredDisplayRole::System),
    );
    add_tool_round(&mut s, "between");
    s.add_message_with_display_role(
        Role::User,
        vec![ContentBlock::attachment(
            "image/webp".into(),
            "private photo".into(),
        )],
        Some(crate::session::StoredDisplayRole::JarvisUser),
    );
    tracking.record_interleave(&s, Some("jarvis_user"));
    s.save()?;
    assert!(input.pending(FIRST));
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    let proof = std::fs::read_to_string(path(SID)?.with_extension("interleaves.json"))?;
    for secret in ["private", SID, GRANT, &f.url] {
        assert!(!proof.contains(secret));
    }
    Session::load(SID)
}

#[tokio::test]
async fn confirmed_human_interleaves_survive_poll_crash_and_phone_suffix_once() -> Result<()> {
    let f = Fixture::new().await?;
    let mut s = interrupted_with_interleaves(&f)?;
    let before = serde_json::to_value(&s.messages)?;
    let mut r = f.open(&s)?;
    let mut active = snapshot("active", &[]);
    active["active_turn_id"] = FIRST.into();
    let poll = f.check(&r, active).await?;
    assert!(r.apply(&mut s, poll)?.active);
    let pending = std::fs::read(path(SID)?)?;
    let body = snapshot("ready", &[(FIRST, false), (SECOND, true)]);
    let answer = f.check(&r, body.clone()).await?;
    assert!(r.apply(&mut s, answer)?.changed);
    drop(r);
    assert_eq!(serde_json::to_value(&s.messages[..8])?, before);
    assert_eq!(s.messages[8].id, reply_id(FIRST));
    assert_eq!(s.messages[10].id, reply_id(SECOND));
    std::fs::write(path(SID)?, pending)?;
    let mut restored = Session::load(SID)?;
    let mut r = f.open(&restored)?;
    let check = f.check(&r, body).await?;
    assert!(!r.apply(&mut restored, check)?.changed);
    drop(r);
    assert_eq!(restored.messages.len(), 11);
    assert!(admit(&restored, "serverless")?.is_some());
    Ok(())
}

#[tokio::test]
async fn interleaves_never_cover_drafts_changed_receipts_or_unknown_effects() -> Result<()> {
    let f = Fixture::new().await?;
    let mut s = interrupted_with_interleaves(&f)?;
    let mut r = f.open(&s)?;
    let refused = blocked("failed", Some(FIRST));
    let before = std::fs::read(path(SID)?)?;
    for case in 0..7 {
        let mut edited = Session::load(SID)?;
        match case {
            0 => edited.messages[3].content = Message::user("change").content.into(),
            1 => edited.messages[7].display_role = None,
            2 => edited.messages[7].content = Message::user("other media").content.into(),
            3 => edited.messages.swap(3, 4),
            4 => edited.messages[6].content = edited.messages[2].content.clone(),
            5 => {
                edited.messages.pop();
            }
            _ => {
                edited.add_message(Role::User, Message::user("private caption").content);
            }
        }
        for response in [refused.clone(), snapshot("ready", &[(FIRST, false)])] {
            let check = f.check(&r, response).await?;
            assert!(r.apply(&mut edited, check).is_err(), "case {case}");
            assert_eq!(std::fs::read(path(SID)?)?, before);
        }
    }
    let file = path(SID)?.with_extension("interleaves.json");
    let proof = std::fs::read(&file)?;
    let check = f.check(&r, refused.clone()).await?;
    std::fs::remove_file(&file)?;
    assert!(r.apply(&mut s, check).is_err());
    drop(r);
    // Same model-usage anchor, unmodified text, surrounding complete tools
    // and an older .bak are insufficient without the original proofs.
    let mut r = f.open(&s)?;
    let check = f.check(&r, refused).await?;
    assert!(r.apply(&mut s, check).is_err());
    drop(r);
    std::fs::write(&file, proof)?;
    let mut r = f.open(&s)?;
    let check = f.check(&r, blocked("unknown_outcome", Some(FIRST))).await?;
    assert!(r.apply(&mut s, check)?.warning == Some(Warning::Unknown));
    drop(r);
    assert!(unknown_turn_code(SID).is_some());
    assert!(admit(&s, "serverless").is_err());
    Ok(())
}

#[tokio::test]
async fn unlabelled_interleave_or_replaced_submission_cannot_witness_a_prompt() -> Result<()> {
    let f = Fixture::new().await?;
    let mut s = Session::create_with_id(SID.to_owned(), None, None);
    s.provider_key = Some("serverless".into());
    let permit = admit(&s, "serverless")?;
    s.add_message(Role::User, Message::user("first").content);
    s.save()?;
    let tracking = Tracking::new(&s, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    let _post = input.record_submission(reqwest::Client::new().post(&f.url), FIRST)?;
    add_tool_round(&mut s, "first");
    s.add_message(Role::User, Message::user("possible draft").content);
    tracking.record_interleave(&s, None);
    tracking.record_interleave(&s, Some("unknown"));
    input.before.submitting(&input.message, SECOND)?.save(SID)?;
    tracking.record_interleave(&s, Some("user"));
    assert!(!path(SID)?.with_extension("interleaves.json").exists());
    add_tool_round(&mut s, "second");
    s.save()?;
    drop((tracking, permit));
    let mut r = f.open(&s)?;
    let check = f.check(&r, blocked("failed", Some(SECOND))).await?;
    assert!(r.apply(&mut s, check).is_err());
    Ok(())
}

#[tokio::test]
async fn preserve_local_tool_receipts_and_a_declined_input_before_the_phone_suffix() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    add_tool_round(&mut session, "tool-1");
    session.save()?;
    let mut recovery = f.open(&session)?;
    let check = f
        .check(&recovery, snapshot("ready", &[(FIRST, false)]))
        .await?;
    recovery.apply(&mut session, check)?;
    assert!(
        f.exchange(&recovery, "404 Not Found", "", None)
            .await
            .is_err()
    );
    drop(recovery);
    let permit = admit(&session, "serverless")?;
    let unsent = session.add_message(Role::User, Message::user("rejected user input").content);
    session.save()?;
    let tracking = Tracking::new(&session, "serverless", permit.as_ref())?;
    let input = tracking.0.as_ref().unwrap();
    let _post = input.record_submission(reqwest::Client::new().post(&f.url), THIRD)?;
    input.rejected(THIRD, true);
    drop(tracking);
    drop(permit);
    assert!(admit(&session, "serverless").is_err());
    let mut recovery = f.open(&session)?;
    let body = snapshot("ready", &[(FIRST, false), (SECOND, true)]);
    let check = f.check(&recovery, body).await?;
    assert!(recovery.apply(&mut session, check)?.changed);
    drop(recovery);
    assert_eq!(session.messages.len(), 7);
    assert!(
        matches!(&session.messages[2].content[0], ContentBlock::ToolResult { content, .. } if content == "private tool result")
    );
    assert_eq!(session.messages[4].id, unsent);
    assert_eq!(session.messages[6].id, reply_id(SECOND));
    assert!(admit(&session, "serverless")?.is_some());
    Ok(())
}
