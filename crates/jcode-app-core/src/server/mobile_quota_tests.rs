//! A gateway can refuse the account before any serving receipt is published.
//! Exercise the real relay: a mock that always reports OAuth hides this case.
use super::*;
use crate::serverless_client::{
    SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
    SERVERLESS_VAULT_KEYS_ENV, ServerlessGatewayProvider,
};
use jcode_env::EnvVarGuard;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const MODEL: &str = "gpt-6.3-astra";
const QUOTA: &str = "turn execution or persistence failed: selected serverless account has exhausted its usage quota";

async fn gateway(
    listener: TcpListener,
    id: String,
    backup: String,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let mut turns = Vec::new();
    let mut worker = None;
    loop {
        let mut socket = BufReader::new(listener.accept().await?.0);
        let mut line = String::new();
        socket.read_line(&mut line).await?;
        let mut len = 0;
        loop {
            let mut h = String::new();
            if socket.read_line(&mut h).await? == 0 || h == "\r\n" {
                break;
            }
            if let Some((key, value)) = h.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                len = value.trim().parse()?;
            }
        }
        if line.starts_with(&format!("POST /v1/sessions/{id}/worker ")) {
            socket
                .get_mut()
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\n\
                Upgrade: jcode-exec-worker\r\nConnection: Upgrade\r\n\r\n",
                )
                .await?;
            worker = Some(socket);
            continue;
        }
        let (status, body) = if line.starts_with("GET /health ") {
            let body = serde_json::json!({"capabilities": [
                "turn_context.v1", "turns.cancel.v1", "turn_controls.v1", "exact_route.v1",
                jcode_serverless::gateway::CAP_TURN_STREAM_V1,
            ]});
            ("200 OK", body.to_string())
        } else {
            assert!(
                worker.is_some() && line.starts_with(&format!("POST /v1/sessions/{id}/turn ")),
                "{line}"
            );
            let mut body = vec![0; len];
            socket.read_exact(&mut body).await?;
            let request: serde_json::Value = serde_json::from_slice(&body)?;
            let serving =
                request["context"]["route"]["api_method"] == format!("openai-oauth@{backup}");
            turns.push(request);
            if serving {
                let body = serde_json::json!({
                    "response": "continued",
                    "served_account": format!("openai:{backup}"),
                    "served_model": MODEL,
                });
                ("200 OK", body.to_string())
            } else {
                ("429 Too Many Requests", QUOTA.to_owned())
            }
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.get_mut().write_all(response.as_bytes()).await?;
        if turns.len() == 3 {
            return Ok(turns);
        }
    }
}

#[tokio::test]
async fn phone_quota_rejection_respects_pin_and_recovers_after_opt_in() -> anyhow::Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut pool = crate::auth::account_pool::AccountPool::default();
    let mut login = |name: &str| -> anyhow::Result<String> {
        let label = crate::auth::codex::upsert_account_from_tokens(
            name,
            &format!("fixture-{name}"),
            "fixture-refresh",
            None,
            Some(9_999_999_999_999),
        )?;
        crate::provider::populate_account_models_for_scope(&label, vec![MODEL.into()]);
        pool.members.push(format!("openai:{label}"));
        Ok(label)
    };
    let primary = login("primary")?;
    let backup = login("backup")?;
    pool.save()?;
    let _env = [
        EnvVarGuard::set(
            SERVERLESS_URL_ENV,
            format!("http://{}", listener.local_addr()?),
        ),
        EnvVarGuard::set(SERVERLESS_TENANT_ENV, "test"),
        EnvVarGuard::set(SERVERLESS_GRANT_ENV, "test:openai:9999999999.fixture"),
        EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "openai"),
        EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, pool.members.join(",")),
        EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "true"),
    ];
    let mut f = fixture_with(Arc::new(ServerlessGatewayProvider::from_env()?)).await;
    let method = format!("openai-oauth@{primary}");
    f.agent
        .lock()
        .await
        .set_model(&format!("{method}:{MODEL}"))?;
    let server = tokio::spawn(gateway(listener, f.session_id.clone(), backup.clone()));
    for automatic in [false, true] {
        if automatic {
            use crate::server::turn_failover::pick_failover_target;
            let mut agent = f.agent.lock().await;
            assert!(agent.active_resolved_credential().is_none());
            assert_eq!(
                agent.session_route_api_method().as_deref(),
                Some(method.as_str())
            );
            assert!(pick_failover_target(&agent, QUOTA, &mut Default::default()).is_none());
            agent.enable_account_failover()?;
            let pick = |error: &str| pick_failover_target(&agent, error, &mut Default::default());
            assert!(pick(&format!("hosted turn not replayable: {QUOTA}")).is_none());
            assert!(pick(&format!("hosted turn outcome unknown: {QUOTA}")).is_none());
            {
                let _off = EnvVarGuard::set("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER", "false");
                assert!(pick(QUOTA).is_none());
            }
            for login in [&primary, &backup] {
                pool.excluded = vec![format!("openai:{login}")];
                pool.save()?;
                assert!(pick(QUOTA).is_none());
            }
            pool.excluded.clear();
            pool.save()?;
            assert!(pick(QUOTA).is_some());
            assert!(agent.active_resolved_credential().is_none());
        }
        f.host.deliver(&f.session_id, "Keep going.").await?;
        let terminal = timeout(Duration::from_secs(15), async {
            loop {
                match unwrap_test_turn_event(f.events.recv().await.unwrap()) {
                    ServerEvent::Error { message, .. } => break Some(message),
                    ServerEvent::Done { .. } => break None,
                    _ => {}
                }
            }
        })
        .await?;
        if automatic {
            assert_eq!(terminal, None);
        } else {
            assert!(
                terminal.as_deref().is_some_and(|s| s.contains(QUOTA)),
                "{terminal:?}"
            );
        }
    }
    let turns = timeout(Duration::from_secs(5), server).await???;
    for (index, (turn, account)) in turns.iter().zip([&primary, &primary, &backup]).enumerate() {
        assert_eq!(turn["prompt"], "Keep going.");
        assert_eq!(turn["context"]["route"]["model"], MODEL);
        assert_eq!(
            turn["context"]["allow_account_failover"]
                .as_bool()
                .unwrap_or_default(),
            index != 0
        );
        assert_eq!(
            turn["context"]["route"]["api_method"],
            format!("openai-oauth@{account}")
        );
    }
    let saved = transcript(&f.agent).await;
    assert_eq!(
        saved.matches("Keep going.").count(),
        2,
        "only the two explicit sends"
    );
    assert_eq!(saved.matches("continued").count(), 1);
    Ok(())
}
