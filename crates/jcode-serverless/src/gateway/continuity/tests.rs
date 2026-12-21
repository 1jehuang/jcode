use super::*;
use crate::gateway::*;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

const ID: &str = "session_finch_1770000000000_cafe000000000000";
const FIRST: &str = "13a99a7b-1aac-44bd-aa55-2573df6c6281";
const SECOND: &str = "a57c7591-f4e0-45ab-bc30-1c5af41f2092";

struct Fixture {
    _root: tempfile::TempDir,
    gateway: ServerlessGateway,
    signer: TenantGrantSigner,
    client: Client,
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    finish: Arc<Notify>,
}

impl Fixture {
    async fn start() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let signer = TenantGrantSigner::new(SecretString::new("continuity"));
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (entered, release) = (started.clone(), finish.clone());
        let handlers = GatewayHandlers {
            mobile_models: Some(|_| vec![]),
            account_verifier: Some(Arc::new(|token| {
                Box::pin(async move {
                    ensure!(token == "owner" || token == "other");
                    TenantId::remote(&token)
                })
            })),
            turn_executor: Some(Arc::new(move |ctx, id, request| {
                let (entered, release) = (entered.clone(), release.clone());
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    ensure!(id == ID && ctx.tenant_id().as_key() == "owner");
                    let mut context = request.context.unwrap();
                    if request.prompt == "pause" {
                        let report = live_event_reporter().unwrap();
                        report(LiveTurnEvent::Reasoning {
                            text: "private-reasoning".into(),
                        });
                        report(LiveTurnEvent::Text {
                            text: "still working".into(),
                        });
                        entered.notify_one();
                        release.notified().await;
                    }
                    if request.prompt == "lost" {
                        return Err(anyhow::Error::new(
                            jcode_tool_types::UnknownToolOutcome::new("lost receipt"),
                        ));
                    }
                    if request.prompt == "phone" {
                        let workspace = ctx.mobile_workspace(&id).unwrap();
                        ensure!(workspace.mobile_id().is_none() && workspace.is_live());
                        ensure!(ctx.execution_scope(&id) != ctx.tenant_id().session_key(&id));
                        ensure!(
                            context.system.is_none() && context.submitting_client_env.is_none()
                        );
                        ensure!(context.tool_scope == Some(ToolScope::Only(vec![])));
                        ensure!(
                            context.history.len() == 2
                                && context.history[1]["content"][0]["text"] == "done on gateway"
                        );
                    }
                    context.history.push(context.current_message.take().unwrap_or_else(|| json!({"role":"user", "content":[{"type":"text","text":request.prompt}]})));
                    context.history.push(json!({"role":"assistant", "content":[{"type":"text","text":"done on gateway"}]}));
                    Ok(TurnResult {
                        context: Some(context),
                        response: "done on gateway".into(),
                        served_account: None,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        };
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            root.path().into(),
            "unused".into(),
            signer.clone(),
            handlers,
        )
        .await?;
        Ok(Self {
            _root: root,
            gateway,
            signer,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()?,
            calls,
            started,
            finish,
        })
    }
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.gateway.addr())
    }
    fn grant(&self, tenant: &str, provider: &str) -> SecretString {
        self.signer
            .issue(&TenantId::remote(tenant).unwrap(), provider, 60)
    }
    fn read(&self, id: &str) -> RequestBuilder {
        self.client
            .get(self.url(&format!("/v1/sessions/{id}/continuity")))
    }
    fn view(&self) -> RequestBuilder {
        self.read(ID)
            .header(GRANT_HEADER, self.grant("owner", "anthropic").expose())
            .header("x-jcode-continuity-view", "mobile")
    }
    fn desktop(&self, turn: &str, prompt: &str) -> RequestBuilder {
        self.client.post(self.url(&format!("/v1/sessions/{ID}/turn")))
            .header(GRANT_HEADER,self.grant("owner","anthropic").expose())
            .header(TURN_ID_HEADER,turn)
            .json(&json!({"provider":"anthropic", "prompt":prompt, "context":{
                "system":"desktop-private-policy", "submitting_client_env":"laptop", "tool_scope":{"only":[]}}}))
    }
    async fn wait_for(&self, state: &str) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let response = self.view().send().await?;
                if response.status() == 200 {
                    let data: Value = response.json().await?;
                    if data["state"] == state {
                        return Ok(data);
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }
}

#[tokio::test]
async fn observes_same_turn_after_stream_loss_without_replay() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.view().send().await?.status(), 404);
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    drop(stream);
    let view = f.wait_for("active").await?;
    assert_eq!(view["active_turn_id"], FIRST);
    assert_eq!(view["session_id"], ID);
    assert_eq!(view["history"]["session_id"], ID);
    assert_eq!(view["history"]["messages"][0]["content"], "pause");
    assert_eq!(view["history"]["messages"][1]["content"], "still working");
    assert!(!view.to_string().contains("private"));
    let cached: Value = f
        .view()
        .header("x-jcode-continuity-known", view["cursor"].as_str().unwrap())
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(cached["cursor"], view["cursor"]);
    assert!(cached.get("history").is_none());
    f.finish.notify_one();
    let final_view = f.wait_for("ready").await?;
    assert_ne!(final_view["cursor"], view["cursor"]);
    assert_eq!(final_view["revision"], FIRST);
    assert_eq!(
        final_view["history"]["messages"][1]["content"],
        "done on gateway"
    );
    let url = f.url(&format!("/v1/sessions/{ID}"));
    let grant = f.grant("owner", "anthropic");
    let raw: Value = f
        .client
        .get(&url)
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await?
        .json()
        .await?;
    assert!(raw.get("native_commits").is_none());
    assert_eq!(
        f.client
            .put(url)
            .header(GRANT_HEADER, grant.expose())
            .json(&raw)
            .send()
            .await?
            .status(),
        409
    );
    let desktop: Value = f
        .read(ID)
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        desktop["committed"],
        json!([{"turn_id":FIRST,"mobile":false,"prompt":"pause","response":"done on gateway"}])
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn scope_and_missing_receipt_never_promote_an_older_success() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.read(ID).send().await?.status(), 401);
    for (tenant, provider, id, status) in [
        ("other", "openai", ID, 404),
        ("owner", "worker", ID, 403),
        ("owner", "anthropic", "session_exec-no", 400),
        ("owner", "anthropic", "session_other", 404),
    ] {
        assert_eq!(
            f.read(id)
                .header(GRANT_HEADER, f.grant(tenant, provider).expose())
                .send()
                .await?
                .status(),
            status
        );
    }
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    let data = f.wait_for("blocked").await?;
    assert_eq!(data["reason"], "unknown_outcome");
    assert_eq!(data["failed_turn_id"], SECOND);
    assert_eq!(data["revision"], FIRST);
    assert!(data.get("history").is_none());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}
