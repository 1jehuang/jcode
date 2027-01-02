use super::*;

const ANCHOR: &str = "x-jcode-desktop-anchor";

#[tokio::test]
async fn desktop_anchor_is_only_a_scoped_read_hint() -> Result<()> {
    let f = Fixture::start().await?;
    let read = || {
        f.read(ID)
            .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
    };
    let with_anchor = || read().header(ANCHOR, FIRST);
    for invalid in [
        read().header(ANCHOR, "not-a-turn"),
        with_anchor().header(ANCHOR, SECOND),
        f.view().header(ANCHOR, FIRST),
        f.desktop(SECOND, "wrong route").header(ANCHOR, FIRST),
    ] {
        assert_eq!(invalid.send().await?.status(), 400);
    }
    assert_eq!(with_anchor().send().await?.status(), 404);
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn on_disk_overflow_is_aligned_for_new_and_rollback_readers() -> Result<()> {
    use crate::gateway::turns::StoredTurn;
    let mut saved = StoredTranscript::default();
    for i in 0..257 {
        let id = uuid::Uuid::new_v4().to_string();
        saved.turns.push(StoredTurn {
            prompt: i.to_string(),
            response: "answer".into(),
        });
        saved.native_commits.push(Commit {
            turn_id: id.clone(),
            mobile: i != 0,
        });
        saved.last_turn_id = Some(id);
    }
    let disk = serde_json::to_value(&saved)?;
    let tail: Vec<Commit> = serde_json::from_value(disk["native_commits"].clone())?;
    assert_eq!(tail.len(), 32);
    for (a, b) in tail.iter().rev().zip(saved.native_commits.iter().rev()) {
        assert_eq!(a.turn_id, b.turn_id);
        assert!(a.mobile);
    }
    let restored: StoredTranscript = serde_json::from_value(disk.clone())?;
    assert_eq!(revision(&restored)?, saved.last_turn_id.as_deref());
    assert_eq!(restored.native_commits.len(), saved.turns.len());
    for (a, b) in restored.native_commits.iter().zip(&saved.native_commits) {
        assert_eq!(a.turn_id, b.turn_id);
        assert_eq!(a.mobile, b.mobile);
    }
    let mut misplaced = disk.clone();
    misplaced["native_commits"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    assert!(serde_json::from_value::<StoredTranscript>(misplaced).is_err());
    let mut corrupt = disk.clone();
    corrupt["native_commits"][0]["earlier"][1]["mobile"] = json!(false);
    assert!(revision(&serde_json::from_value(corrupt)?).is_err());
    let mut duplicate = disk;
    duplicate["native_commits"][0]["earlier"][0]["turn_id"] =
        json!(saved.last_turn_id.unwrap().to_uppercase());
    assert!(revision(&serde_json::from_value(duplicate)?).is_err());
    Ok(())
}

#[tokio::test]
async fn long_phone_run_survives_the_legacy_window_and_desktop_return() -> Result<()> {
    let f = Fixture::start().await?;
    let desktop = || {
        f.read(ID)
            .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
    };
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let mut ids = vec![FIRST.to_owned()];
    let mut history = Vec::new();
    // One acknowledged desktop exchange followed by 46 phone turns.
    // Repeated text cannot establish identity or disambiguate a short suffix.
    for _ in 0..46 {
        let id = uuid::Uuid::new_v4().to_string();
        let prev = ids.last().unwrap();
        let ack = f
            .phone(&id, prev)
            .json(&json!({"session_id":ID,"revision":prev,"content":"again"}))
            .send()
            .await?;
        assert_eq!(ack.status(), 202);
        assert_eq!(f.wait_for("ready").await?["revision"], id);
        ids.push(id);
        for (role, text) in [("user", "again"), ("assistant", "done on gateway")] {
            history.push(json!({"role":role,"content":[{"type":"text","text":text}]}));
        }
    }
    let legacy: Value = desktop().send().await?.error_for_status()?.json().await?;
    let tail = legacy["committed"].as_array().unwrap();
    assert_eq!(tail.len(), 32);
    assert_eq!(tail[0]["turn_id"], ids[ids.len() - 32]);
    for from in [0, 3, 40, ids.len() - 1] {
        let view: Value = desktop()
            .header(ANCHOR, &ids[from])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(view["revision"], *ids.last().unwrap());
        let pairs = view["committed"].as_array().unwrap();
        assert_eq!(pairs.len(), ids.len() - from);
        for (i, pair) in pairs.iter().enumerate() {
            assert_eq!(pair["turn_id"], ids[from + i]);
            assert_eq!(pair["mobile"], from + i > 0);
            assert!(pair.get("earlier").is_none());
        }
    }
    let unknown: Value = desktop()
        .header(ANCHOR, THIRD)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unknown, legacy, "a request cannot manufacture an anchor");
    assert_eq!(f.calls.load(Ordering::SeqCst), ids.len());
    assert_eq!(
        f.phone(FIRST, ids.last().unwrap()).send().await?.status(),
        409
    );
    let raw: Value = f
        .client
        .get(f.url(&format!("/v1/sessions/{ID}")))
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(raw.get("native_commits").is_none());
    assert_eq!(raw["turns"].as_array().unwrap().len(), ids.len());
    f.desktop(THIRD, "back")
        .header("X-Jcode-Continuity-Revision", ids.last().unwrap())
        .json(&json!({"provider":"anthropic","prompt":"back","context":{"history":history}}))
        .send()
        .await?
        .error_for_status()?;
    let after: Value = desktop()
        .header(ANCHOR, FIRST)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(after["revision"], THIRD);
    assert_eq!(after["committed"].as_array().unwrap().len(), 32);
    assert_eq!(f.calls.load(Ordering::SeqCst), ids.len() + 1);
    Ok(())
}
