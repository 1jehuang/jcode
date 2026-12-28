use super::ExecutionTarget::{Device, Sandbox};
use super::cancellation::with_live_progress;
use super::*;
use serde_json::json;

fn fixture(dir: &std::path::Path, account: &str) -> Result<TenantContext> {
    TenantContext::remote(
        TenantId::remote(account)?,
        dir,
        "http://127.0.0.1:1",
        SecretString::new("not-a-real-grant"),
    )
}

#[tokio::test]
async fn ordered_guests_concurrent_requests_and_disconnections_are_observations_only() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let first = fixture(root.path(), "history-account")?;
    let second = fixture(root.path(), "other-history-account")?;
    let id = "session_exec-history-mixed";
    let scope = first.execution_scope(id);
    let progress = Arc::new(LiveProgress::default());
    let activity = with_live_progress(progress.clone(), async {
        EnvironmentActivity::begin(&first, id).unwrap()
    })
    .await;
    let rows = || serde_json::to_value(&progress.snapshot().execution_environments).unwrap();
    assert_eq!(rows(), json!([]));
    let online = Arc::new(AtomicBool::new(true));
    let old = Arc::new(AtomicBool::new(true));
    let observe = |key, busy| EnvironmentActivity::observe(&scope, key, &online, busy);
    for name in ["bad/dir", "sk-secret", "local", "device\\n", "sandbox"] {
        observe(Device(name.into()), false);
    }
    assert_eq!(rows(), json!([]));
    let first_job = EnvironmentActivity::observe(&scope, Sandbox([1; 32]), &old, true).unwrap();
    let parallel = observe(Sandbox([1; 32]), true).unwrap();
    let other_guest = observe(Sandbox([2; 32]), true).unwrap();
    observe(Device("desk".into()), false);
    assert_eq!(
        rows(),
        json!([
            {"kind":"sandbox","name":"Sandbox 1","state":"busy"},
            {"kind":"sandbox","name":"Sandbox 2","state":"busy"},
            {"kind":"device","name":"desk","state":"idle"}
        ])
    );
    let seq = progress.snapshot().seq;
    drop(first_job);
    old.store(false, Ordering::Release);
    EnvironmentActivity::refresh(&scope);
    assert_eq!(
        progress.snapshot().seq,
        seq,
        "stale transport must not retire a new one"
    );
    assert_eq!(rows()[0]["state"], "busy");
    drop(parallel);
    assert_eq!(rows()[0]["state"], "idle");
    assert_eq!(rows()[1]["state"], "busy");
    drop(other_guest);
    online.store(false, Ordering::Release);
    EnvironmentActivity::refresh(&scope);
    assert_eq!(rows()[2]["state"], "offline");
    assert!(!progress.snapshot().observed_work());
    assert!(progress.snapshot().events.is_empty());
    assert!(
        mobile_snapshot(&first, id).is_empty(),
        "different execution origin"
    );
    assert!(mobile_snapshot(&second, id).is_empty());
    let other = Arc::new(LiveProgress::default());
    let _separate = with_live_progress(other.clone(), async {
        EnvironmentActivity::begin(&second, id)
    })
    .await;
    assert_eq!(other.snapshot().execution_environments, Some(Vec::new()));
    drop(activity);
    assert!(EnvironmentActivity::lookup(&scope).is_none());
    let replay = Arc::new(LiveProgress::default());
    let _activity = with_live_progress(replay.clone(), async {
        EnvironmentActivity::begin(&first, id)
    })
    .await;
    let reconnected = Arc::new(AtomicBool::new(true));
    EnvironmentActivity::observe(&scope, Sandbox([2; 32]), &reconnected, false);
    let fresh = replay.snapshot().execution_environments.clone().unwrap();
    assert_eq!(fresh.len(), 3);
    assert_eq!(fresh[1].name, "Sandbox 2");
    assert!(fresh.iter().all(|r| r.state == State::Idle));
    assert!(!serde_json::to_string(&*replay.snapshot())?.contains("not-a-real-grant"));
    assert_eq!(
        rows()[2]["state"],
        "offline",
        "must not update a retired reporter"
    );
    Ok(())
}

#[tokio::test]
async fn receipt_capture_freezes_only_the_finishing_turn() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = fixture(root.path(), "receipt-account")?;
    let id = "session_exec-history-receipt";
    let scope = ctx.execution_scope(id);
    let begin = |progress| {
        with_live_progress(progress, async {
            EnvironmentActivity::begin(&ctx, id).unwrap()
        })
    };
    let progress = Arc::new(LiveProgress::default());
    let activity = begin(progress.clone()).await;
    let online = Arc::new(AtomicBool::new(true));
    let start =
        || EnvironmentActivity::observe(&scope, Device("laptop".into()), &online, true).unwrap();
    let job = start();
    let seq = progress.snapshot().seq;
    let receipt = EnvironmentActivity::capture_receipt(&scope, &progress).unwrap();
    assert_eq!(receipt[0].state, State::Busy);

    // The job finishes during persistence, before the stream's final flush.
    drop(job);
    assert_eq!(progress.snapshot().seq, seq);
    assert_eq!(
        progress.snapshot().execution_environments.as_ref(),
        Some(&receipt)
    );

    let next = Arc::new(LiveProgress::default());
    let current = begin(next.clone()).await;
    assert!(Arc::ptr_eq(&activity, &current));
    let state = || next.snapshot().execution_environments.as_ref().unwrap()[0].state;
    assert_eq!(state(), State::Idle);
    let job = start();
    assert_eq!(state(), State::Busy);
    // Even a stale capture must not detach the new reporter.
    assert_eq!(
        EnvironmentActivity::capture_receipt(&scope, &progress),
        Some(receipt)
    );
    drop(job);
    assert_eq!(state(), State::Idle);
    Ok(())
}

#[tokio::test]
async fn background_receipts_follow_the_same_scoped_chat_and_never_grant_authority() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = fixture(root.path(), "background-account")?;
    let id = "session_exec-history-background";
    let scope = ctx.execution_scope(id);
    let progress = Arc::new(LiveProgress::default());
    let old = with_live_progress(progress.clone(), async {
        EnvironmentActivity::begin(&ctx, id).unwrap()
    })
    .await;
    let online = Arc::new(AtomicBool::new(true));
    let job = EnvironmentActivity::observe(&scope, Device("laptop".into()), &online, true);
    drop(old);
    let next = Arc::new(LiveProgress::default());
    let _current = with_live_progress(next.clone(), async {
        EnvironmentActivity::begin(&ctx, id).unwrap()
    })
    .await;
    let state = |p: &LiveProgress| p.snapshot().execution_environments.as_ref().unwrap()[0].state;
    assert_eq!(state(&next), State::Busy);
    drop(job);
    assert_eq!(state(&next), State::Idle);
    assert_eq!(state(&progress), State::Busy);
    assert!(EnvironmentActivity::begin(&ctx, id).is_none());
    assert!(
        with_live_progress(next, async {
            EnvironmentActivity::begin(&ctx, "../escape")
        })
        .await
        .is_none()
    );
    Ok(())
}

#[test]
fn restored_mobile_status_requires_a_live_connection_in_the_same_scope() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = fixture(root.path(), "presence-account")?;
    let id = "session_exec-first";
    let second = "session_exec-second";
    let one = ctx.tenant_id().session_key(&format!("mobile::{id}"));
    let all = ctx.tenant_id().session_key("mobile::*");
    let desk = Device("desk".into());
    let guest = Sandbox([8; 32]);
    let alive = Arc::new(AtomicBool::new(true));
    let old = EnvironmentActivity::connected(&one, desk.clone(), &alive);
    let _other = EnvironmentActivity::connected("another-account::mobile::*", desk.clone(), &alive);
    assert!(mobile_snapshot(&ctx, id).is_empty());
    let saved = serde_json::to_vec(&[&desk, &guest])?;
    for chat in [id, second] {
        ctx.store().replace_scoped(path(chat, true), &saved)?;
    }
    let states = |chat: &str| {
        mobile_snapshot(&ctx, chat)
            .into_iter()
            .map(|r| r.state)
            .collect::<Vec<_>>()
    };
    use State::{Idle, Offline};
    assert_eq!(states(id), [Idle, Offline]);
    assert_eq!(states(second), [Offline, Offline]);
    let replacement = Arc::new(AtomicBool::new(true));
    let newer = EnvironmentActivity::connected(&one, desk.clone(), &replacement);
    drop(old);
    let _guest = EnvironmentActivity::connected(&one, guest, &alive);
    assert_eq!(states(id), [Idle, Idle]);
    replacement.store(false, Ordering::Release);
    assert_eq!(states(id), [Offline, Idle]);
    drop(newer);
    let _shared = EnvironmentActivity::connected(&all, desk, &alive);
    assert_eq!(states(second), [Idle, Offline]);
    clear_mobile(&ctx, id)?;
    assert!(mobile_snapshot(&ctx, id).is_empty());
    assert_eq!(states(second), [Idle, Offline]);
    Ok(())
}

#[tokio::test]
async fn maximum_membership_rejects_extra_keys_without_renumbering_guests() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = fixture(root.path(), "bounded-history")?;
    let id = "bounded-membership";
    let scope = ctx.execution_scope(id);
    let progress = Arc::new(LiveProgress::default());
    let _activity = with_live_progress(progress.clone(), async {
        EnvironmentActivity::begin(&ctx, id).unwrap()
    })
    .await;
    let online = Arc::new(AtomicBool::new(true));
    for i in 0..=LIMIT {
        EnvironmentActivity::observe(&scope, Sandbox([i as u8; 32]), &online, false);
    }
    let last =
        EnvironmentActivity::observe(&scope, Sandbox([(LIMIT - 1) as u8; 32]), &online, true);
    assert!(last.is_some());
    let rows = progress.snapshot().execution_environments.clone().unwrap();
    assert_eq!(rows.len(), LIMIT);
    assert_eq!(rows[0].name, "Sandbox 1");
    assert_eq!(rows[LIMIT - 1].name, format!("Sandbox {LIMIT}"));
    assert_eq!(rows[LIMIT - 1].state, State::Busy);
    Ok(())
}
