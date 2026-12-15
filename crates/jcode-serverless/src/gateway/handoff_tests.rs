use super::*;
use serde_json::json;

struct Fixture {
    _root: tempfile::TempDir,
    gateway: ServerlessGateway,
    client: reqwest::Client,
    grant: SecretString,
    store: crate::TenantStore,
}

const SNAPSHOT: &str = "handoffs/session.json";

impl Fixture {
    async fn new(ttl: u64) -> Self {
        let root = tempfile::tempdir().unwrap();
        let tenant = TenantId::remote("rolling").unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("test-key"));
        let grant = signer.issue(&tenant, "openai", ttl);
        let store = crate::TenantStore::for_tenant(root.path(), tenant).unwrap();
        let executor: TurnExecutor = Arc::new(|_, _, request| {
            Box::pin(async move {
                let context = request.context.unwrap();
                let response = if let Some(state) = take_resume() {
                    assert_eq!(state, json!({"completed": 1}));
                    if request.prompt == "missing after handoff" {
                        assert!(LiveVaultSync::capture().request());
                        return Err(VaultRouteError::Missing.into());
                    }
                    format!(
                        "resumed:{}:{}",
                        context.feedback_enabled, context.retry_recoverable_rate_limits
                    )
                } else {
                    assert_eq!(requested(), yield_state(json!({"completed": 1})));
                    "finished here".into()
                };
                Ok(TurnResult {
                    response,
                    usage: None,
                    served_account: None,
                    context: None,
                })
            })
        });
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            root.path().into(),
            "http://unused".into(),
            signer,
            GatewayHandlers {
                turn_executor: Some(executor),
                admin_token: Some(SecretString::new("drain-test")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        Self {
            _root: root,
            gateway,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            grant,
            store,
        }
    }

    fn post(&self, token: Option<&str>, body: &Value) -> reqwest::RequestBuilder {
        let path = if token.is_some() { "resume" } else { "turn" };
        let post = self
            .client
            .post(format!(
                "http://{}/v1/sessions/session/{path}",
                self.gateway.addr()
            ))
            .header(GRANT_HEADER, self.grant.expose())
            .header(TURN_ID_HEADER, "same-turn")
            .header("x-jcode-handoff", "v1")
            .json(body);
        match token {
            Some(token) => post.header("x-jcode-resume", token),
            None => post,
        }
    }

    async fn drain(&self) {
        self.client
            .post(format!("http://{}/v1/admin/drain", self.gateway.addr()))
            .header(ADMIN_TOKEN_HEADER, "drain-test")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
}

fn native_request() -> Value {
    json!({"prompt":"continue", "provider":"openai", "context":{
        "feedback_enabled":true, "retry_recoverable_rate_limits":true,
        "submitting_client_env":"laptop", "route":{"model":"original"},
        "history":[{"role":"user","content":[{"type":"text","text":"prior"}]}]
    }})
}

#[tokio::test]
async fn legacy_handoff_keeps_original_policy_and_tool_state() {
    let f = Fixture::new(600).await;
    let request = native_request();
    // Older executors ignored the client's two opt-ins when decoding /turn.
    let mut saved = request.clone();
    let context = saved["context"].as_object_mut().unwrap();
    context.remove("feedback_enabled");
    context.remove("retry_recoverable_rate_limits");
    let pending = json!({"tenant":"rolling", "session":"session", "turn":"same-turn",
        "token":"receipt", "expires":now_unix_s()+120, "request":saved, "state":{"completed":1}});
    f.store
        .replace_scoped(SNAPSHOT, &serde_json::to_vec(&pending).unwrap())
        .unwrap();
    let resume = |body: &Value| f.post(Some("receipt"), body).send();
    for (key, value) in [
        ("submitting_client_env", json!("other")),
        ("allow_account_failover", json!(true)),
        ("route", json!({"model":"different"})),
        ("history", json!([])),
        ("worker_handles_tools", json!(true)),
    ] {
        let mut changed = request.clone();
        changed["context"][key] = value;
        assert_eq!(resume(&changed).await.unwrap().status(), 409, "{key}");
    }
    let response = resume(&request).await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert_eq!(
        response.json::<Value>().await.unwrap()["response"],
        "resumed:false:false"
    );
    assert_eq!(resume(&request).await.unwrap().status(), 409);
}

#[tokio::test]
async fn handoff_binds_even_fields_the_draining_gateway_did_not_decode() {
    let f = Fixture::new(600).await;
    f.drain().await;
    let mut original = native_request();
    original["context"]["future_policy"] = json!(true);
    let first = f
        .post(None, &original)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let receipt = first["handoff"].as_str().unwrap();
    let resume = |body: &Value| f.post(Some(receipt), body).send();
    let mut changed = original.clone();
    changed["context"]["feedback_enabled"] = json!(false);
    assert_eq!(resume(&changed).await.unwrap().status(), 409);
    assert_eq!(resume(&native_request()).await.unwrap().status(), 409);
    let result = resume(&original)
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["response"], "resumed:true:true");
    assert_eq!(resume(&original).await.unwrap().status(), 409);
}

#[tokio::test]
async fn first_inference_after_handoff_cannot_become_a_fresh_vault_retry() {
    let f = Fixture::new(600).await;
    f.drain().await;
    let mut request = native_request();
    request["prompt"] = json!("missing after handoff");
    let first = f
        .post(None, &request)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let receipt = first["handoff"].as_str().unwrap();
    let response = f.post(Some(receipt), &request).send().await.unwrap();
    assert_eq!(response.status(), 409);
    let body = response.text().await.unwrap();
    assert!(body.contains(HOSTED_NO_REPLAY));
    assert!(body.ends_with(&VaultRouteError::Missing.to_string()));
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
    assert_eq!(
        f.post(Some(receipt), &request)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
}

#[tokio::test]
async fn handoff_defers_when_client_grant_cannot_cover_reconnect() {
    let f = Fixture::new(60).await;
    f.drain().await;
    let response = f.post(None, &native_request()).send().await.unwrap();
    assert_eq!(
        response.json::<Value>().await.unwrap()["response"],
        "finished here"
    );
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
}
