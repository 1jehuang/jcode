use super::*;

#[tokio::test]
async fn lost_owner_after_a_commit_only_allows_new_input_on_the_exact_pair() -> Result<()> {
    let f = Fixture::start().await?;
    // Subsequent rolls must preserve this feature, not just read continuity.
    let health: Value = f.client.get(f.url("/health")).send().await?.json().await?;
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cap| cap == "native.after_turn.v1")
    );
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    // Simulate the process disappearing after dispatch, before it wrote a seal.
    let path = f
        ._root
        .path()
        .join(format!("tenants/owner/sessions/{ID}.checkpoint.json"));
    let mut cp: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    cp.as_object_mut().unwrap().remove("continuity");
    cp["unfinished"] = json!(true);
    cp["pending_turn_id"] = json!(SECOND);
    std::fs::write(&path, cp.to_string())?;
    let phone = f.wait_for("blocked").await?;
    assert_eq!(phone["reason"], "interrupted");
    assert_eq!(phone["revision"], FIRST);
    assert_eq!(phone["after_turn_id"], SECOND);
    assert!(phone.get("failed_turn_id").is_none());
    assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
    assert_eq!(
        f.fresh(THIRD, FIRST, Some(FIRST)).send().await?.status(),
        409
    );
    assert_eq!(
        f.fresh(SECOND, SECOND, Some(FIRST)).send().await?.status(),
        409
    );
    assert_eq!(std::fs::read_to_string(&path)?, cp.to_string());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    // The fixture checks the prior committed pair and rejects any failed input.
    assert_eq!(
        f.fresh(THIRD, SECOND, Some(FIRST)).send().await?.status(),
        202
    );
    let ready = f.wait_for("ready").await?;
    assert_eq!(ready["revision"], THIRD);
    assert_eq!(ready["history"]["messages"].as_array().unwrap().len(), 4);
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}
