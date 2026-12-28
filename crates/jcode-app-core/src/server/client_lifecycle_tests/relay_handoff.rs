use super::*;
use crate::serverless_client::{
    HostedTurnKey, SERVERLESS_RUNTIME_ENV,
    continuity::{Recovery, tests::relay_reload::released},
    daemon_pool,
};
use jcode_env::EnvVarGuard as Env;
use std::fs;

fn pool() -> Result<Vec<Env>> {
    let guards = vec![
        Env::set(SERVERLESS_RUNTIME_ENV, "serverless"),
        Env::capture("JCODE_SOCKET"),
        Env::capture("JCODE_PER_RUN_SERVER_OWNER_PID"),
        Env::capture("JCODE_SERVERLESS_POOL_PROVIDER"),
        Env::capture("JCODE_SERVERLESS_POOL_SOCKET"),
    ];
    daemon_pool::select("auto")?;
    Ok(guards)
}

fn request(f: &Fixture) -> Result<serde_json::Value> {
    let cwd = released(f)?;
    let digest = Recovery::for_relay_reload(SID, &cwd)?.2;
    Ok(json!({"type":"subscribe", "id":7, "target_session_id":SID,
        "working_dir":cwd, "client_instance_id":"desktop", "supports_turn_identity":true,
        "relay_handoff":digest}))
}

async fn refused((task, mut reader, writer): TestConnection) -> Result<()> {
    loop {
        match receive(&mut reader).await {
            ServerEvent::Ack { id: 7 } => (),
            ServerEvent::Error {
                id: 7,
                message,
                retry_after_secs: None,
            } if message == UNVERIFIED => break,
            event => panic!("unexpected guarded response: {event:?}"),
        }
    }
    drop((reader, writer));
    timeout(Duration::from_secs(5), task).await???;
    Ok(())
}

#[tokio::test]
async fn relay_handoff_cannot_be_a_takeover_live_attach_or_new_session() -> Result<()> {
    let f = Fixture::new().await?;
    let _pool = pool()?;
    let req = request(&f)?;
    let sessions = SessionAgents::default();
    let connect = daemon_connections_with_state(
        Hosted::ReadOnly,
        sessions.clone(),
        Clients::default(),
        Default::default(),
    );
    for (key, value) in [
        ("target_session_id", json!(null)),
        ("target_session_id", json!("session_missing")),
        ("working_dir", json!(null)),
        ("allow_session_takeover", json!(true)),
        ("require_live", json!(true)),
        ("continue_on_disconnect", json!(true)),
        ("relay_handoff", json!(vec![0u8; 32])),
    ] {
        let mut invalid = req.clone();
        invalid[key] = value;
        let mut c = connect();
        send(&mut c.2, invalid).await;
        refused(c).await?;
        assert!(
            sessions.read().await.is_empty(),
            "left a placeholder for {key}"
        );
    }
    let live = Arc::new(Mutex::new(Agent::new_with_session(
        Arc::new(Hosted::ReadOnly),
        Registry::empty(),
        Session::load(SID)?,
        None,
    )));
    sessions.register_new(SID.into(), live.clone()).await?;
    let mut c = connect();
    send(&mut c.2, req).await;
    refused(c).await?;
    assert!(Arc::ptr_eq(&live, &sessions.read().await[SID]));
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    Ok(())
}

#[tokio::test]
async fn relay_handoff_rechecks_lock_after_subscribe_ack() -> Result<()> {
    use std::io::Write;
    let f = Fixture::new().await?;
    let _pool = pool()?;
    let req = request(&f)?;
    let sessions = SessionAgents::default();
    let gate = sessions.reserve(SID).await;
    let mut c = daemon_connections_with_state(
        Hosted::ReadOnly,
        sessions.clone(),
        Clients::default(),
        Default::default(),
    )();
    send(&mut c.2, req).await;
    assert!(matches!(
        receive(&mut c.1).await,
        ServerEvent::Ack { id: 7 }
    ));
    let key = HostedTurnKey::for_session(SID);
    let mut lock = key.reserve_local_resume().unwrap();
    lock.write_all(FIRST.as_bytes())?;
    drop(lock);
    drop(gate);
    refused(c).await?;
    assert!(sessions.read().await.is_empty());
    assert_eq!(
        key.reserve_local_resume().unwrap().metadata()?.len(),
        FIRST.len() as u64
    );
    Recovery::require_unowned(SID)?;
    Ok(())
}

#[tokio::test]
async fn relay_handoff_rechecks_ownership_after_the_authenticated_get() -> Result<()> {
    let f = Fixture::new().await?;
    let _pool = pool()?;
    let req = request(&f)?;
    let sessions = SessionAgents::default();
    let saved = serde_json::to_value(Session::load(SID)?.messages)?;
    let mut c = daemon_connections_with_state(
        Hosted::ReadOnly,
        sessions.clone(),
        Clients::default(),
        Default::default(),
    )();
    send(&mut c.2, req).await;
    let (reader, headers) = timeout(Duration::from_secs(5), f.request()).await??;
    assert!(headers.starts_with(&format!("GET /v1/sessions/{SID}/continuity ")));
    assert!(
        HostedTurnKey::for_session(SID)
            .reserve_local_resume()
            .is_err()
    );
    // A marker for our PID is invisible to the ordinary foreign-owner check.
    let pid = std::process::id();
    crate::storage::register_active_pid(SID, pid);
    Fixture::reply(
        reader,
        "200 OK",
        &snapshot("ready", &[(FIRST, false)]).to_string(),
    )
    .await?;
    refused(c).await?;
    assert!(sessions.read().await.is_empty());
    assert_eq!(
        fs::read_to_string(crate::storage::active_pids_dir().unwrap().join(SID))?,
        pid.to_string()
    );
    assert_eq!(pending_turn_id(SID).as_deref(), Some(FIRST));
    assert_eq!(serde_json::to_value(Session::load(SID)?.messages)?, saved);
    Ok(())
}
