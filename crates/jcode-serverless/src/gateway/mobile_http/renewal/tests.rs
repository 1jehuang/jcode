use super::*;
use std::future::pending;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

fn fixture(expires: u64) -> (Arc<SecretString>, TenantContext, MobileWorkspace) {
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
    (account, ctx, workspace)
}

fn request() -> TurnRequest {
    serde_json::from_str(r#"{"prompt":"fixture","provider":"openai"}"#).unwrap()
}

#[tokio::test(start_paused = true)]
async fn two_hour_turn_retries_without_stacking_time_or_extending_git() {
    let (account, _ctx, work) = fixture(3600);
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
    let (_account, _ctx, work) = fixture(3);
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
        let (_owner, ctx, turn) = fixture(now_unix_s() + 30);
        let verify: AccountVerifier = Arc::new(move |_| {
            Box::pin(async move {
                anyhow::ensure!(other, "denied");
                TenantId::remote("bob")
            })
        });
        let calls = Arc::new(AtomicU64::new(0));
        let seen = calls.clone();
        let executor: TurnExecutor = Arc::new(move |ctx, id, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                assert!(!ctx.sandbox_workspace(&id).unwrap().device_authorized());
                Ok(TurnResult {
                    response: "continued".into(),
                    context: None,
                    usage: None,
                    served_account: None,
                })
            })
        });
        let run = MobileWorkspace::with_device_renewal(executor, verify);
        assert_eq!(
            run(ctx, "room".into(), request()).await.unwrap().response,
            "continued"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(!turn.device_authorized());
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_drops_verifier_without_extending_owner_or_cached_tools() {
    let (owner, ctx, tool) = fixture(now_unix_s() + 30);
    let started = Arc::new(Notify::new());
    let check = started.clone();
    let verify: AccountVerifier = Arc::new(move |_| {
        let signal = check.clone();
        Box::pin(async move {
            signal.notify_one();
            pending().await
        })
    });
    let run = MobileWorkspace::with_device_renewal(Arc::new(|_, _, _| Box::pin(pending())), verify);
    let mut turn = run(ctx, "room".into(), request());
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

#[tokio::test]
async fn no_reverification_for_dead_expired_unscoped_or_env_denied_requests() {
    let verify: AccountVerifier = Arc::new(|_| panic!("unexpected verification"));
    let executor: TurnExecutor =
        Arc::new(|_, _, _| Box::pin(async { anyhow::bail!("fixture done") }));
    let run = MobileWorkspace::with_device_renewal(executor, verify);
    for case in ["expired", "gone", "session", "policy", "legacy"] {
        let (owner, mut ctx, _tool) = fixture(if case == "expired" {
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
            run(ctx, session.into(), req).await.unwrap_err().to_string(),
            "fixture done"
        );
    }
}
