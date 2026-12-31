use super::*;
use std::future::pending;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

fn fixture(
    expires: u64,
) -> (
    tempfile::TempDir,
    Arc<SecretString>,
    TenantContext,
    MobileWorkspace,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = TenantContext::remote(
        TenantId::remote("alice").unwrap(),
        dir.path(),
        "unused",
        SecretString::new("fixture"),
    )
    .unwrap();
    let account = Arc::new(SecretString::new("account-fixture"));
    let workspace = MobileWorkspace::native(&ctx, "room", &account, expires);
    ctx.sandbox = Some(workspace.clone());
    (dir, account, ctx, workspace)
}

fn request() -> TurnRequest {
    serde_json::from_str(r#"{"prompt":"fixture","provider":"openai"}"#).unwrap()
}

#[tokio::test(start_paused = true)]
async fn two_hour_turn_retries_without_stacking_time_or_extending_git() {
    let (_dir, account, _ctx, work) = fixture(3600);
    let selected = work.clone();
    let origin = Instant::now();
    let now = move || origin.elapsed().as_secs();
    let times = Arc::new(StdMutex::new(Vec::new()));
    let calls = times.clone();
    let verify: AccountVerifier = Arc::new(move |value| {
        assert_eq!(value, "account-fixture");
        let mut checks = calls.lock().unwrap();
        checks.push(now());
        let attempt = checks.len();
        Box::pin(async move {
            match attempt {
                1 => Err(AccountCheckUnavailable.into()),
                2 => pending().await, // bounded by REQUEST_READ_TIMEOUT
                _ => TenantId::remote("alice"),
            }
        })
    });
    let at = |second| sleep_until(origin + Duration::from_secs(second));
    let check = async {
        at(3554).await;
        assert!(times.lock().unwrap().is_empty());
        at(3572).await;
        assert_eq!(selected.device_authority().expires, 3600);
        assert_eq!(Arc::strong_count(&account), 1);
        at(3600).await;
        assert_eq!(*times.lock().unwrap(), [3555, 3556, 3573]);
        assert_eq!(selected.device_authority().expires, 7173);
        assert!(!work.git_authority().active(now()));
        assert!(
            selected
                .device_authority()
                .permits_device(true, true, now())
        );
        assert!(
            !selected
                .device_authority()
                .permits_device(true, false, now())
        );
        at(7200).await;
        assert_eq!(*times.lock().unwrap(), [3555, 3556, 3573, 7128]);
        assert_eq!(work.device_authority().expires, 10728);
        assert_eq!(work.git_authority().expires, 3600);
    };
    tokio::select! {
        biased;
        _ = work.renew_devices(&verify, now) => panic!("stopped renewing a live turn"),
        _ = check => (),
    }
}

#[tokio::test(start_paused = true)]
async fn late_success_cannot_resurrect_a_cached_grant() {
    let (_dir, _account, _ctx, work) = fixture(3);
    let now = AtomicU64::new(0);
    let verify: AccountVerifier = Arc::new(|_| Box::pin(async { TenantId::remote("alice") }));
    // The verifier returns ready even though the wall clock just reached
    // the cutoff. Tokio's timeout alone cannot be the authority here.
    work.renew_devices(&verify, || now.fetch_add(3, Ordering::SeqCst))
        .await;
    assert_eq!(now.load(Ordering::SeqCst), 6);
    assert_eq!(work.device_authority().expires, 3);
    assert!(!work.device_authority().active(3));
}

#[tokio::test(start_paused = true)]
async fn verifier_denial_or_different_account_revokes_before_expiry_but_does_not_replay_work() {
    for other in [false, true] {
        let (_dir, _owner, ctx, turn) = fixture(now_unix_s() + 30);
        let verify: AccountVerifier = Arc::new(move |_| {
            Box::pin(async move {
                anyhow::ensure!(other, "denied");
                TenantId::remote("bob")
            })
        });
        let mut calls = 0;
        let result = MobileWorkspace::meter_turn(&ctx, "room", &request(), Some(verify), async {
            calls += 1;
            assert!(!turn.device_authorized());
            Ok("continued")
        })
        .await
        .unwrap();
        assert_eq!(result, "continued");
        assert_eq!(calls, 1);
        assert!(!turn.device_authorized());
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_drops_verifier_without_extending_owner_or_cached_tools() {
    let (_dir, owner, ctx, tool) = fixture(now_unix_s() + 30);
    let started = Arc::new(Notify::new());
    let check = started.clone();
    let verify: AccountVerifier = Arc::new(move |_| {
        let signal = check.clone();
        Box::pin(async move {
            signal.notify_one();
            pending().await
        })
    });
    let req = request();
    let mut turn = Box::pin(MobileWorkspace::meter_turn(
        &ctx,
        "room",
        &req,
        Some(verify.clone()),
        pending::<Result<()>>(),
    ));
    tokio::select! {
        _ = &mut turn => panic!("executor exited"),
        _ = started.notified() => (),
    }
    assert_eq!(Arc::strong_count(&owner), 1);
    assert_eq!(Arc::strong_count(&started), 3);
    drop(turn);
    assert_eq!(Arc::strong_count(&started), 2);
    assert!(tool.is_live()); // HTTP response still owns the account.
    assert!(!tool.device_authorized());
    assert!(!tool.permits_selection(Some(&tool), true));
}

#[tokio::test(start_paused = true)]
async fn parked_todo_keeps_account_check_alive_without_polling_executor() -> Result<()> {
    let original = now_unix_s() + 30;
    let (_dir, _owner, ctx, tool) = fixture(original);
    let parked = Arc::new(Notify::new());
    let verified = Arc::new(Notify::new());
    let wait = parked.clone();
    let release = verified.clone();
    let verify: AccountVerifier = Arc::new(move |_| {
        let wait = wait.clone();
        let release = release.clone();
        Box::pin(async move {
            wait.notified().await;
            release.notify_one();
            TenantId::remote("alice")
        })
    });
    let req = request();
    let turn = MobileWorkspace::meter_turn(&ctx, "room", &req, Some(verify), async {
        usage::park_for_todo_event(async move {
            parked.notify_one();
            verified.notified().await;
            Ok(())
        })
        .await?;
        assert!(tool.device_authority().expires > original);
        assert_eq!(tool.git_authority().expires, original);
        Ok(())
    });
    timeout(Duration::from_secs(5), turn).await??;
    assert!(!tool.device_authorized());
    Ok(())
}

#[tokio::test]
async fn no_reverification_for_dead_expired_unscoped_or_env_denied_requests() {
    let verify: AccountVerifier = Arc::new(|_| panic!("unexpected verification"));
    for case in ["expired", "gone", "session", "policy", "legacy"] {
        let (_dir, owner, mut ctx, _tool) = fixture(if case == "expired" {
            0
        } else {
            now_unix_s() + 20
        });
        let mut req = request();
        match case {
            "gone" => drop(owner),
            "legacy" => ctx.sandbox = None,
            "policy" => {
                req = serde_json::from_str(
                    r#"{"prompt":"fixture","context":{"tool_scope":{"except":["env"]}}}"#,
                )
                .unwrap()
            }
            _ => (),
        }
        let session = if case == "session" {
            "elsewhere"
        } else {
            "room"
        };
        assert_eq!(
            MobileWorkspace::meter_turn(&ctx, session, &req, Some(verify.clone()), async {
                Ok("fixture done")
            })
            .await
            .unwrap(),
            "fixture done"
        );
    }
}
