use super::*;

fn phone_run() -> Value {
    let ids: Vec<_> = (0..46).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let mut commits = vec![(FIRST, false)];
    commits.extend(ids.iter().map(|id| (id.as_str(), true)));
    snapshot("ready", &commits)
}

async fn read_from(f: &Fixture, recovery: &Recovery, anchor: &str, view: &Value) -> Result<Check> {
    let respond = async {
        let (peer, headers) = f.request().await?;
        assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity HTTP/1.1\r\n")));
        assert!(
            headers
                .lines()
                .any(|h| h.eq_ignore_ascii_case(&format!("x-jcode-desktop-anchor: {anchor}")))
        );
        assert!(
            !headers
                .to_ascii_lowercase()
                .contains("x-jcode-continuity-revision:")
        );
        Fixture::reply(peer, "200 OK", &view.to_string()).await
    };
    let ((), check) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::try_join!(respond, recovery.check())
    })
    .await??;
    Ok(check)
}

#[tokio::test]
async fn long_phone_run_is_restored_once_from_last_desktop_receipt() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let initial = snapshot("ready", &[(FIRST, false)]);
    let check = read_from(&f, &recovery, FIRST, &initial).await?;
    assert!(recovery.apply(&mut session, check)?.changed);
    drop(recovery);
    let before = std::fs::read(path(SID)?)?;
    let mut recovery = f.open(&session)?;
    let view = phone_run();
    let check = read_from(&f, &recovery, FIRST, &view).await?;
    assert!(recovery.apply(&mut session, check)?.changed);
    let last = view["revision"].as_str().unwrap();
    assert_eq!(session.messages.len(), 94);
    for (pair, receipt) in session
        .messages
        .chunks_exact(2)
        .zip(view["committed"].as_array().unwrap())
    {
        assert_eq!(pair[1].id, reply_id(receipt["turn_id"].as_str().unwrap()));
    }
    drop(recovery);
    // Crash after saving messages but before the new cursor reached disk.
    std::fs::write(path(SID)?, before)?;
    let mut session = Session::load(SID)?;
    let mut recovery = f.open(&session)?;
    let check = read_from(&f, &recovery, FIRST, &view).await?;
    assert!(!recovery.apply(&mut session, check)?.changed);
    assert_eq!(session.messages.len(), 94);
    let tail = snapshot("ready", &[(last, true)]);
    let check = read_from(&f, &recovery, last, &tail).await?;
    assert!(!recovery.apply(&mut session, check)?.changed);
    assert_eq!(local_cursor(SID).unwrap().head.unwrap().turn_id, last);
    Ok(())
}

#[tokio::test]
async fn long_receipt_chain_never_bridges_expired_foreign_or_repeated_ids() -> Result<()> {
    let f = Fixture::new().await?;
    let mut session = f.pending()?;
    let mut recovery = f.open(&session)?;
    let original = std::fs::read(path(SID)?)?;
    let full = phone_run();
    for (i, field, value) in [
        (0, "turn_id", json!(SECOND)),
        (20, "mobile", json!(false)),
        (39, "turn_id", json!(FIRST)),
    ] {
        let mut bad = full.clone();
        bad["committed"][i][field] = value;
        assert!(f.check(&recovery, bad).await.is_err());
    }
    let mut old = full.clone();
    old["committed"].as_array_mut().unwrap().drain(..15);
    assert!(f.check(&recovery, old).await.is_err());
    assert_eq!(std::fs::read(path(SID)?)?, original);
    assert_eq!(Session::load(SID)?.messages.len(), 1);
    let check = read_from(&f, &recovery, FIRST, &full).await?;
    assert!(recovery.apply(&mut session, check)?.changed);
    assert_eq!(session.messages.len(), 94);
    Ok(())
}
