use super::*;
use crate::gateway::cancellation::TurnCancellations;

#[test]
fn never_enqueue_on_another_registration_or_after_stop() -> Result<()> {
    let registry = Arc::new(TurnCancellations::default());
    let old = registry.register("owner", ID, FIRST)?;
    let stale = old.progress.clone();
    drop(old);
    let new = registry.register("owner", ID, FIRST)?;
    let send = |progress, id: &str| {
        registry.enqueue(
            "owner",
            ID,
            FIRST,
            InterleaveRequest {
                content: "hello".into(),
                display_role: Some("user".into()),
                client_id: Some(id.into()),
                images: vec![],
            },
            Some(progress),
        )
    };
    assert!(!send(&stale, SECOND));
    assert!(send(&new.progress, SECOND));
    assert!(!send(&new.progress, SECOND));
    assert_eq!(
        new.progress.snapshot().inbox.pop().unwrap().content,
        "hello"
    );
    // Drained, but the injection reporter has not run yet.
    assert!(!send(&new.progress, &SECOND.to_uppercase()));
    registry.cancel("owner", ID, FIRST)?;
    assert!(!send(&new.progress, THIRD));
    assert!(new.progress.snapshot().inbox.is_empty());
    Ok(())
}

#[tokio::test]
async fn phone_progress_is_passive_and_only_the_scoped_user_text_is_queued() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "local-follow")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?;
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let base = f.url(&format!("/v1/sessions/{ID}/turns/{FIRST}"));
    let grant = f.grant("owner", "anthropic");
    let request = |req: RequestBuilder| {
        req.header(GRANT_HEADER, grant.expose())
            .header("x-jcode-continuity-view", "mobile")
    };
    let get = |action| request(f.client.get(format!("{base}/{action}")));
    let send = |body: Value| request(f.client.post(format!("{base}/interleave"))).json(&body);
    assert_eq!(get("result").send().await?.status(), 404);
    assert_eq!(get("progress").send().await?.status(), 200);
    let good = json!({"content":"new input", "display_role":"user", "client_id":SECOND});
    for (field, bad) in [
        ("content", json!("  ")),
        ("content", json!("a".repeat(200_001))),
        ("display_role", json!("system")),
        ("display_role", json!("jarvis_user")),
        ("client_id", json!(FIRST.to_ascii_uppercase())),
        ("client_id", json!("not-an-id")),
        ("client_id", json!("00000000-0000-0000-0000-000000000000")),
        ("history", json!([])),
        ("images", json!([])),
    ] {
        let mut invalid = good.clone();
        invalid[field] = bad;
        assert_eq!(send(invalid).send().await?.status(), 400);
    }
    assert_eq!(send(good.clone()).send().await?.status(), 202);
    assert_eq!(send(good.clone()).send().await?.status(), 409);
    f.finish.notify_one();
    assert_eq!(f.wait_for("ready").await?["revision"], FIRST);
    assert_eq!(get("progress").send().await?.status(), 404);
    assert_eq!(send(good).send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    drop(stream);
    Ok(())
}
