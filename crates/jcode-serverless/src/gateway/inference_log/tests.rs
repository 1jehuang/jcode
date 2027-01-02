use super::*;
use crate::{SecretString, TenantId, auth_proxy::TenantGrantSigner};
use serde_json::Value;

fn log(store: TenantStore, link: Uuid, turn: &str) -> (Scope, InferenceLog) {
    let state = Arc::new(State {
        link,
        snapshot: Mutex::new(Snapshot {
            tenant_id: store.tenant_id().as_key().into(),
            session_id: "same".into(),
            turn_id: turn.into(),
            ..Default::default()
        }),
        store,
    });
    (Scope(state.clone()), InferenceLog(Some(state)))
}

#[test]
fn inference_records_are_tenant_bound_monotone_and_lease_fenced() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = |name| TenantStore::for_tenant(temp.path(), TenantId::remote(name)?);
    let a = store("first")?;
    let b = store("second")?;
    let file = "inference/same.json";
    let link = Uuid::new_v4();
    let (scope, ledger) = log(a.clone(), link, "first-turn");
    assert!(ledger.start(1, None).is_err());
    assert!(ledger.start(1, Some(Uuid::new_v4())).is_err());
    assert!(a.read_optional(file)?.is_none());
    let mut first = ledger.start(1, Some(link))?;
    let mut fork = ledger.start(2, Some(link))?;
    assert!(ledger.start(1, Some(link)).is_err());
    assert!(b.read_optional(file)?.is_none());
    first.record(6, InferenceStep::Callback)?;
    first.record(6, InferenceStep::Answer)?;
    assert!(first.record(5, InferenceStep::Detached).is_err());
    first.record(6, InferenceStep::Detached)?;
    first.record(6, InferenceStep::Reattached)?;
    first.record(8, InferenceStep::Finished)?;
    let bytes = a.read_scoped(file)?;
    assert!(!std::str::from_utf8(&bytes)?.contains(&link.to_string()));
    let saved: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(saved["finished"], 1);
    assert_eq!(saved["reattachments"], 1);
    assert_eq!(saved["pending"]["2"]["step"], "dispatched");
    assert_eq!(saved["tenant_id"], "first");
    drop(scope);
    let (_guard, next) = log(a.clone(), link, "second-turn");
    let _second = next.start(3, Some(link))?;
    assert!(fork.record(4, InferenceStep::Finished).is_err());
    assert!(ledger.start(4, Some(link)).is_err());
    drop(fork);
    let saved: Value = serde_json::from_slice(&a.read_scoped(file)?)?;
    assert_eq!(saved["turn_id"], "second-turn");
    b.write_scoped("inference", b"not a directory")?;
    let (_guard, blocked) = log(b, link, "other-turn");
    assert!(blocked.start(1, Some(link)).is_err());
    Ok(())
}

#[test]
fn worker_uuid_cannot_be_submitted_twice_after_process_loss() -> Result<()> {
    let base = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("test-signing-key"));
    let ctx = |name| -> Result<_> {
        let mut ctx = TenantContext::hosted(
            TenantId::remote(name)?,
            base.path(),
            "http://127.0.0.1:1",
            &signer,
            "worker",
            60,
        )?;
        ctx.grant_provider = Some("worker".into());
        Ok(ctx)
    };
    let id = Uuid::new_v4().to_string();
    let saved = serde_json::json!({"tenant_id":"first","session_id":"opaque","provider":"worker","prompt":"","unfinished":true,"pending_turn_id":id,"updated_at_unix_s":1});
    ctx("first")?.store().replace_scoped(
        "sessions/opaque.checkpoint.json",
        &serde_json::to_vec(&saved)?,
    )?;
    let restarted = ctx("first")?;
    assert!(
        continuity::prepare_attempt(&restarted, "opaque", &id.to_ascii_uppercase(), false).is_err()
    );
    let (old, ids) =
        continuity::prepare_attempt(&restarted, "opaque", &Uuid::new_v4().to_string(), false)?;
    assert!(!old.unwrap().can_dispatch());
    assert_eq!(ids[0], id);
    assert!(
        continuity::prepare_attempt(&ctx("second")?, "opaque", &id, false)?
            .0
            .is_none()
    );
    Ok(())
}
