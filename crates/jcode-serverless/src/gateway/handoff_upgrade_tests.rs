use super::*;
use upgrade::{HEADER, PROTOCOL, Runtime, Stage};

fn target() -> Runtime {
    Runtime {
        revision: "0123456789".into(),
        semver: "2.3.4".into(),
        ..Runtime::current()
    }
}

impl Fixture {
    async fn route(&self, target: Option<&Runtime>) -> Value {
        let action = if target.is_some() { "drain" } else { "undrain" };
        let post = self
            .client
            .post(format!("http://{}/v1/admin/{action}", self.gateway.addr()))
            .header(ADMIN_TOKEN_HEADER, "drain-test");
        response_json(if let Some(next) = target {
            post.json(next)
        } else {
            post
        })
        .await
    }

    async fn versioned(&self, version: u16) -> reqwest::Response {
        self.post(None, &native_request())
            .header(HEADER, version.to_string())
            .header(STREAM_TURN_HEADER, "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    }

    async fn stage(&self) -> Stage {
        let progress = self
            .lookup("same-turn", "progress")
            .await
            .json::<LiveTurnProgress>()
            .await
            .unwrap();
        assert!(!progress.observed_work());
        progress.runtime.unwrap().stage
    }
}

#[tokio::test]
async fn planned_upgrade_streams_identity_then_consumes_one_checkpoint_on_successor() {
    let old = Fixture::new(600).await;
    let new = Fixture::on_volume(600, old.root.clone()).await;
    let health: Value = old
        .client
        .get(format!("http://{}/health", old.gateway.addr()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["runtime"], json!(Runtime::current()));
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(upgrade::CAPABILITY))
    );
    let stream = old.versioned(PROTOCOL).await;
    assert_eq!(old.stage().await, Stage::Running);
    assert_eq!(old.route(Some(&target())).await["target"], json!(target()));
    assert_eq!(old.stage().await, Stage::Waiting);
    old.finish_round.notify_one();
    let wire = stream.text().await.unwrap();
    let mut frames = wire
        .lines()
        .filter_map(|s| s.strip_prefix("data: "))
        .map(|s| serde_json::from_str::<Value>(s).unwrap());
    let end = frames.next_back().unwrap();
    assert_eq!(end["type"], "end");
    assert!(frames.any(|v| v["runtime"]["stage"] == "moving" && v["runtime"]["target"] == json!(target())));
    let body: Value = serde_json::from_str(end["body"].as_str().unwrap()).unwrap();
    let token = body["handoff"].as_str().unwrap();
    let resume = || new.post(Some(token), &native_request()).header(HEADER, "2");
    let snapshot = old.store.read_optional(SNAPSHOT).unwrap().unwrap();
    let mut saved: Value = serde_json::from_slice(&snapshot).unwrap();
    saved["checkpoint"] = json!(42);
    old.store
        .replace_scoped(SNAPSHOT, &serde_json::to_vec(&saved).unwrap())
        .unwrap();
    assert_eq!(resume().send().await.unwrap().status(), 409);
    assert!(new.issued.lock().unwrap().is_empty());
    old.store.replace_scoped(SNAPSHOT, &snapshot).unwrap();
    assert_eq!(
        response_json(resume()).await["response"],
        "resumed:true:true"
    );
    assert_eq!(resume().send().await.unwrap().status(), 409);
    assert_eq!(new.issued.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn incompatible_client_or_checkpoint_preserves_existing_execution() {
    for (client, minimum, checkpoint, stage) in [
        (1, 2, 1, Stage::ClientUpdate),
        (2, 3, 1, Stage::ClientUpdate),
        (2, 1, 7, Stage::CheckpointMismatch),
    ] {
        let f = Fixture::new(600).await;
        let stream = f.versioned(client).await;
        let next = Runtime {
            protocol: 3,
            min_protocol: minimum,
            checkpoint,
            ..target()
        };
        f.route(Some(&next)).await;
        assert_eq!(f.stage().await, stage);
        f.finish_round.notify_one();
        assert_eq!(terminal_body(stream).await["response"], "finished here");
        assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
        assert_eq!(f.issued.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn malformed_drain_and_rollback_cannot_strand_a_turn() {
    let f = Fixture::new(600).await;
    for value in ["0", "01", "+2", "65536", "1,2"] {
        assert_eq!(
            f.post(None, &native_request())
                .header(HEADER, value)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        f.post(None, &native_request())
            .header(HEADER, "2")
            .header(HEADER, "1")
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert!(f.issued.lock().unwrap().is_empty());
    let stream = f.versioned(PROTOCOL).await;
    let bad = Runtime {
        min_protocol: 3,
        ..target()
    };
    assert_eq!(
        f.client
            .post(format!("http://{}/v1/admin/drain", f.gateway.addr()))
            .header(ADMIN_TOKEN_HEADER, "drain-test")
            .json(&bad)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(f.stage().await, Stage::Running);
    f.route(Some(&target())).await;
    assert_eq!(f.stage().await, Stage::Waiting);
    f.route(None).await;
    assert_eq!(f.stage().await, Stage::Running);
    f.finish_round.notify_one();
    assert_eq!(terminal_body(stream).await["response"], "finished here");
}

#[tokio::test]
async fn workspace_handoff_requires_independent_proof_and_preserves_claims() -> Result<()> {
    let old = Fixture::new(600).await;
    let new = Fixture::on_volume(600, old.root.clone()).await;
    let turn = uuid::Uuid::new_v4().to_string();
    let mut request = native_request();
    request["prompt"] = json!("guarded workspace");
    let caps = format!("turns.v1,env.sandbox.v1,{}", upgrade::WORKSPACE);
    let stream = old
        .post_turn(&turn, None, &request)
        .header(HEADER, "2")
        .header(STREAM_TURN_HEADER, "1")
        .header(CAPABILITIES_HEADER, &caps)
        .bearer_auth("test-account-only")
        .send()
        .await?
        .error_for_status()?;
    old.route(Some(&target())).await;
    old.finish_round.notify_one();
    let receipt = terminal_body(stream).await;
    assert_eq!(receipt["reverify_workspace"], true);
    let token = receipt["handoff"].as_str().unwrap();
    let saved = old.store.read_optional(SNAPSHOT)?.unwrap();
    assert!(!String::from_utf8_lossy(&saved).contains("test-account-only"));
    let resume = || {
        new.client
            .post(format!(
                "http://{}/v1/sessions/session/workspace-resume",
                new.gateway.addr()
            ))
            .header(HEADER, "2")
            .header(CAPABILITIES_HEADER, &caps)
            .header(TURN_ID_HEADER, &turn)
            .header("x-jcode-handoff", "v1")
            .header("x-jcode-resume", token)
            .header(GRANT_HEADER, old.grant.expose())
            .json(&request)
    };
    assert_eq!(
        new.post_turn(&turn, Some(token), &request)
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(resume().send().await?.status(), 400);
    assert_eq!(
        resume()
            .bearer_auth("different-account")
            .send()
            .await?
            .status(),
        403
    );
    assert_eq!(old.store.read_optional(SNAPSHOT)?.unwrap(), saved);
    assert!(new.issued.lock().unwrap().is_empty());
    assert_eq!(
        response_json(resume().bearer_auth("test-account-only")).await["response"],
        "resumed:true:true"
    );
    assert_eq!(
        resume()
            .bearer_auth("test-account-only")
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(new.issued.lock().unwrap().len(), 1);
    Ok(())
}

#[tokio::test]
async fn uncertain_tool_outcome_is_never_a_migration_boundary() {
    let f = Fixture::new(600).await;
    let mut request = native_request();
    request["prompt"] = json!("uncertain");
    let stream = f
        .post(None, &request)
        .header(HEADER, "2")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await
        .unwrap();
    f.route(Some(&target())).await;
    f.finish_round.notify_one();
    let wire = stream.text().await.unwrap();
    assert!(wire.contains("unknown_outcome") && wire.contains("finished here"));
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
}
