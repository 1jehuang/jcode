//! Exercise the desktop's durable submission witness, not just Provider::complete.
use super::*;
use crate::agent::Agent;
use crate::message::{ContentBlock, Message, Role, StreamEvent, ToolDefinition};
use crate::provider::external::{GROK_BUILD_RUNTIME, register_external_provider};
use crate::provider::{EventStream, ModelRoute, Provider};
use crate::session::Session;
use crate::tool::Registry;
use jcode_env::EnvVarGuard as Env;
use jcode_serverless::{
    SecretString, TenantId,
    auth_proxy::{AuthProxyServer, TenantGrantSigner, TenantSecretVault},
};
use serde_json::{Value, json};
use std::sync::Mutex;

const OPENAI: &str = "openai-api:gpt-5.4";
const GROK: &str = "grok-build:grok-4.6";
const TURNS: [(&str, &str, &str); 3] = [
    (OPENAI, "dialogue-prompt-one", "dialogue-reply-one"),
    (GROK, "dialogue-prompt-two", "dialogue-reply-two"),
    (OPENAI, "dialogue-prompt-three", "dialogue-reply-three"),
];

#[derive(Default)]
struct Trace {
    session: String,
    calls: Vec<Call>,
}

struct Call {
    runtime: &'static str,
    turn_id: String,
    messages: Vec<Message>,
}

#[derive(Clone)]
struct Scripted {
    runtime: &'static str,
    model: &'static str,
    trace: Arc<Mutex<Trace>>,
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        self.runtime
    }
    fn model(&self) -> String {
        self.model.into()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    fn set_model(&self, model: &str) -> Result<()> {
        anyhow::ensure!(
            model.rsplit(':').next() == Some(self.model),
            "unexpected model {model}"
        );
        Ok(())
    }
    fn model_routes(&self) -> Vec<ModelRoute> {
        vec![ModelRoute {
            model: self.model(),
            provider: self.display_name(),
            api_method: if self.runtime == GROK_BUILD_RUNTIME {
                "grok-build-acp"
            } else {
                "openai-api-key"
            }
            .into(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        }]
    }
    async fn complete(
        &self,
        messages: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let mut trace = self.trace.lock().unwrap();
        let &(_, _, reply) = TURNS
            .get(trace.calls.len())
            .context("unexpected extra inference")?;
        let turn_id =
            pending_turn_id(&trace.session).context("missing desktop submission witness")?;
        trace.calls.push(Call {
            runtime: self.runtime,
            turn_id,
            messages: messages.to_vec(),
        });
        Ok(Box::pin(futures::stream::iter([
            Ok(StreamEvent::ResolvedModel {
                model: self.model(),
            }),
            Ok(StreamEvent::TextDelta(reply.into())),
            Ok(StreamEvent::MessageEnd {
                stop_reason: Some("end_turn".into()),
            }),
        ])))
    }
}

// Ignore gateway-injected system reminders and optional timestamp prefixes.
fn dialogue(messages: &[Message]) -> Vec<(Role, &str)> {
    let mut rows = Vec::new();
    for message in messages {
        for block in &message.content {
            if let ContentBlock::Text { text, .. } = block
                && let Some(start) = text.find("dialogue-")
            {
                rows.push((message.role.clone(), &text[start..]));
            }
        }
    }
    rows
}

const CHILD: &str = "JCODE_TEST_MIXED_TURNS_CHILD";

// Provider factories and the gateway flag are process-global. Also keep the
// gateway dependency's background release lookup on a loopback-only sink.
fn isolated(name: &str) -> Result<()> {
    let home = tempfile::tempdir()?;
    let sink = std::net::TcpListener::bind("127.0.0.1:0")?;
    let mut child = jcode_env::command(std::env::current_exe()?);
    child.env_clear();
    for key in [
        "PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "SYSTEMROOT",
        "RUST_MIN_STACK",
    ] {
        if let Some(value) = jcode_env::var_os(key) {
            child.env(key, value);
        }
    }
    let output = child
        .args([name, "--nocapture"])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("JCODE_TEST_SESSION", "1")
        .env("JCODE_NO_TELEMETRY", "1")
        .env("ALL_PROXY", format!("http://{}", sink.local_addr()?))
        .env("NO_PROXY", "127.0.0.1")
        .current_dir(home.path())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "mixed gateway test failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn native_worker_native_turns_share_one_desktop_session() -> Result<()> {
    if jcode_env::var_os(CHILD).is_none() {
        return isolated("native_worker_native_turns_share_one_desktop_session");
    }
    let home = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let tenant = TenantId::remote("mixed-turns")?;
    let signer = TenantGrantSigner::new(SecretString::new("mixed-turns-test-signing-key"));
    let native = signer.issue(&tenant, "openai", 3600);
    let vault = TenantSecretVault::new();
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse()?,
        "127.0.0.1:1".parse()?,
        signer.clone(),
        vault.clone(),
    )
    .await?;
    let trace = Arc::new(Mutex::new(Trace::default()));
    let hosted = Scripted {
        runtime: "openai",
        model: "gpt-5.4",
        trace: trace.clone(),
    };
    let gateway = crate::serverless_runtime::start_loopback_gateway(
        storage.path().into(),
        format!("http://{}", proxy.addr()),
        signer,
        Arc::new(move |ctx, provider| {
            anyhow::ensure!(ctx.tenant_id().as_key() == "mixed-turns" && provider == "openai");
            Ok(hosted.fork())
        }),
        Arc::new(|token| {
            Box::pin(async move {
                anyhow::ensure!(token == "mixed-test-account", "wrong account");
                TenantId::remote("mixed-turns")
            })
        }),
    )
    .await?;
    let url = format!("http://{}", gateway.addr());
    let _env = [
        Env::set("JCODE_RUNTIME_DIR", home.root().join("run")),
        Env::set("JCODE_SOCKET", home.root().join("mixed.sock")),
        Env::set(SERVERLESS_RUNTIME_ENV, "serverless"),
        Env::set(SERVERLESS_URL_ENV, &url),
        Env::set(SERVERLESS_TENANT_ENV, tenant.as_key()),
        Env::set(SERVERLESS_GRANT_ENV, native.expose()),
        Env::set(SERVERLESS_PROVIDER_ENV, "openai"),
        Env::set(SERVERLESS_VAULT_KEYS_ENV, "openai-api"),
        Env::set("OPENAI_API_KEY", "synthetic-openai-key"),
        Env::set("JCODE_API_KEY", "mixed-test-account"),
        Env::set("GROK_HOME", home.external_dir()),
    ];
    let local = Scripted {
        runtime: GROK_BUILD_RUNTIME,
        model: "grok-4.6",
        trace: trace.clone(),
    };
    register_external_provider(GROK_BUILD_RUNTIME, move || Arc::new(local.clone()));
    crate::auth::AuthStatus::invalidate_cache();
    let relay = Arc::new(ServerlessGatewayProvider::from_env()?);
    let grants = relay
        .grant_lifecycle
        .as_ref()
        .context("missing grant lifecycle")?;
    let other_session = relay.fork();
    let mut agent = Agent::new(relay.clone(), Registry::empty());
    let session = agent.session_id().to_owned();
    trace.lock().unwrap().session = session.clone();
    let mut expected = Vec::new();
    let mut commits = Vec::new();
    for (i, (route, prompt, reply)) in TURNS.into_iter().enumerate() {
        if route == GROK {
            crate::env::set_var("GROK_DEPLOYMENT_KEY", "synthetic-grok-key");
            relay.on_provider_login(Some("grok-build"));
        }
        let catalog = relay.model_routes();
        assert_eq!(
            catalog.iter().any(|r| r.available && r.model == GROK),
            i > 0
        );
        assert!(
            catalog
                .iter()
                .any(|r| r.available && r.api_method == "openai-api-key")
        );
        agent.set_model(route)?;
        let (scope, runtime, method) = if route == GROK {
            ("worker", GROK_BUILD_RUNTIME, "grok-build-acp")
        } else {
            ("openai", "openai", "openai-api-key")
        };
        assert_eq!(relay.lock_selection().provider, scope);
        assert_eq!(relay.active_route_api_method().as_deref(), Some(method));
        let response =
            tokio::time::timeout(Duration::from_secs(20), agent.run_once_capture(prompt)).await??;
        assert_eq!(response, reply);
        let grant = grants.grant(scope).await?;
        assert!(credential_lifecycle::expiry(&grant, tenant.as_key(), scope).is_some());
        // Neither desktop login nor the real worker grant exchange can
        // import or replace a native credential.
        assert_eq!(
            vault.routing_snapshot(tenant.as_key())["routing_revision"],
            0
        );
        assert_eq!(agent.session_id(), session);
        assert_eq!(jcode_env::var(SERVERLESS_PROVIDER_ENV)?, "openai");
        assert!(jcode_env::var(SERVERLESS_GRANT_ENV)? == native.expose());
        assert_eq!(pending_turn_id(&session), None);
        let trace = trace.lock().unwrap();
        assert_eq!(trace.calls.len(), i + 1);
        let call = &trace.calls[i];
        assert_eq!(call.runtime, runtime);
        expected.push((Role::User, prompt));
        assert_eq!(dialogue(&call.messages), expected);
        expected.push((Role::Assistant, reply));
        let saved = Session::load(&session)?;
        assert_eq!(saved.route_api_method.as_deref(), Some(method));
        assert_eq!(
            saved.model.as_deref(),
            route.split_once(':').map(|(_, m)| m)
        );
        assert_eq!(dialogue(&saved.messages_for_provider_uncached()), expected);
        let last = saved.messages.last().context("missing desktop reply")?;
        assert_eq!(last.id, format!("message_hosted_{}_reply", call.turn_id));
        commits.push(json!({
            "turn_id": call.turn_id, "mobile": false, "prompt": prompt, "response": reply
        }));
    }
    let snapshot: Value = build_http_client(&url)?
        .get(format!("{url}/v1/sessions/{session}/continuity"))
        .header(GRANT_HEADER, native.expose())
        .timeout(Duration::from_secs(5))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(snapshot["session_id"], session);
    assert_eq!(snapshot["state"], "ready");
    assert_eq!(snapshot["revision"], commits[2]["turn_id"]);
    assert_eq!(snapshot["committed"], Value::Array(commits));
    // A removed profile sharing the native model ID must not restore onto
    // that account. It stays blocked until the user chooses a route again.
    let mut stale = Session::load(&session)?;
    stale.id = "stale-desktop-route".into();
    stale.route_api_method = Some("openai-compatible:removed-endpoint".into());
    let mut resumed = Agent::new_with_session(relay.fork(), Registry::empty(), stale, None);
    assert!(
        resumed
            .ensure_session_lease()
            .unwrap_err()
            .to_string()
            .contains("desktop provider")
    );
    resumed.set_model(OPENAI)?;
    resumed.ensure_session_lease()?;
    assert_eq!(trace.lock().unwrap().calls.len(), 3);
    // Native logins do update the vault, and all open forks use the new
    // inventory without disturbing their selected routes or the launch env.
    let _claude = Env::set("ANTHROPIC_API_KEY", "synthetic-anthropic-key");
    relay.on_provider_login(Some("claude-api"));
    tokio::time::timeout(Duration::from_secs(10), async {
        while other_session.auth_model_refresh_pending() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert_eq!(
        vault.routing_snapshot(tenant.as_key())["routing_revision"],
        1
    );
    assert!(
        other_session
            .model_routes()
            .iter()
            .any(|r| r.api_method == "anthropic-api-key" && r.available)
    );
    assert_eq!(
        relay.active_route_api_method().as_deref(),
        Some("openai-api-key")
    );
    assert_eq!(jcode_env::var(SERVERLESS_VAULT_KEYS_ENV)?, "openai-api");
    crate::tool::remote_exec::unregister_session_worker(&tenant.session_key(&session)).await;
    Ok(())
}
