use super::*;

fn store(root: &std::path::Path) -> Store {
    Store(
        crate::TenantStore::for_tenant(root, crate::TenantId::remote("upgraded").unwrap()).unwrap(),
    )
}

#[test]
fn utc_month_rollover_and_leap_year() {
    assert_eq!(month_bounds(0), (0, 31 * 86_400_000));
    let feb_2024 = 1_706_745_600_000;
    let march_2024 = 1_709_251_200_000;
    assert_eq!(month_bounds(feb_2024), (feb_2024, march_2024));
    assert_eq!(month_bounds(march_2024 - 1), (feb_2024, march_2024));
    assert_eq!(month_bounds(march_2024).0, march_2024);
}

#[test]
fn exhaustion_reload_and_month_reset() {
    let dir = tempfile::tempdir().unwrap();
    let now = 1_706_745_600_000;
    let s = store(dir.path());
    s.transaction(now, |state, limit, _| {
        state.used_ms = limit - 250;
        Ok(())
    })
    .unwrap();
    assert_eq!(s.reserve(now).unwrap().0, 250);
    let reloaded = store(dir.path());
    let error = reloaded.reserve(now).unwrap_err();
    let exhausted = error.downcast_ref::<Exhausted>().unwrap();
    assert_eq!(exhausted.limit_seconds, 180_000.0);
    assert_eq!(exhausted.remaining_seconds, 0.0);
    assert_eq!(exhausted.reset_at_unix_s, 1_709_251_200);
    assert_eq!(exhausted.code, "serverless_hours_exhausted");
    assert_eq!(reloaded.reserve(1_709_251_200_000).unwrap().0, 1000);
}

#[test]
fn concurrent_store_instances_never_overspend_and_tenants_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let now = 1_706_745_600_000;
    store(&a)
        .transaction(now, |state, limit, _| {
            state.used_ms = limit - 8000;
            Ok(())
        })
        .unwrap();
    let workers: Vec<_> = (0..32)
        .map(|_| {
            let a = a.clone();
            std::thread::spawn(move || store(&a).reserve(now).is_ok())
        })
        .collect();
    let successes = workers
        .into_iter()
        .map(|w| usize::from(w.join().unwrap()))
        .sum::<usize>();
    assert_eq!(successes, 8);
    assert!(store(&a).reserve(now).is_err());
    assert!(store(&b).reserve(now).is_ok());
}

#[test]
fn reservations_stop_exactly_at_month_boundary() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        store(dir.path())
            .reserve(1_709_251_200_000 - 123)
            .unwrap()
            .0,
        123
    );
}

#[tokio::test]
async fn exhausted_meter_never_polls_executor() {
    let dir = tempfile::tempdir().unwrap();
    let tenant = crate::TenantId::remote("test").unwrap();
    let ctx = TenantContext::remote(tenant, dir.path(), "test", crate::SecretString::new("test"))
        .unwrap();
    Store(ctx.store().clone())
        .transaction(now_ms().unwrap(), |s, limit, _| {
            s.used_ms = limit;
            Ok(())
        })
        .unwrap();
    let called = std::sync::atomic::AtomicBool::new(false);
    let result = meter(&ctx, async {
        called.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    })
    .await;
    assert!(result.unwrap_err().downcast_ref::<Exhausted>().is_some());
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn local_meter_never_creates_accounting_storage() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = TenantContext::local(dir.path().to_path_buf());
    assert_eq!(meter(&ctx, async { Ok(42) }).await.unwrap(), 42);
    assert!(!dir.path().join("serverless-usage").exists());
}

#[tokio::test]
async fn parked_todo_refunds_idle_time_and_checks_quota_before_resuming() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::remote(
        crate::TenantId::remote("listener")?,
        dir.path(),
        "test",
        crate::SecretString::new("test"),
    )?;
    let ledger = Store(ctx.store().clone());
    let result = meter(&ctx, async {
        park_for_todo_event(async move {
            // The first slice is no longer held. Simulate another request
            // consuming the remaining allowance while this one is asleep.
            ledger.transaction(now_ms()?, |s, limit, _| {
                assert!(s.used_ms < SLICE_MS);
                s.used_ms = limit;
                Ok(())
            })
        })
        .await?;
        // Returning Ok would mean the executor ran without an allowance.
        Ok(())
    })
    .await;
    assert!(result.unwrap_err().downcast_ref::<Exhausted>().is_some());
    Ok(())
}

#[tokio::test]
async fn cancelling_parked_todo_drops_the_listener_with_the_turn() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::remote(
        crate::TenantId::remote("listener")?,
        dir.path(),
        "test",
        crate::SecretString::new("test"),
    )?;
    let (start, started) = tokio::sync::oneshot::channel();
    let (finish, signal) = tokio::sync::oneshot::channel();
    let turn = meter(
        &ctx,
        park_for_todo_event(async move {
            start.send(()).unwrap();
            Ok(signal.await?)
        }),
    );
    tokio::select! {
        _ = started => (),
        _ = turn => panic!("turn ended before signal"),
    }
    assert!(finish.send(()).is_err());
    Ok(())
}

#[test]
#[ignore = "subprocess helper, invoked by cross_process_lock_prevents_overspend"]
fn process_reservation_child() {
    let path = jcode_env::var_os("JCODE_USAGE_TEST_STORE").expect("test store");
    let result = store(std::path::Path::new(&path)).reserve(1_706_745_600_000);
    std::process::exit(if result.is_ok() { 0 } else { 10 });
}

#[test]
fn cross_process_lock_prevents_overspend() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path())
        .transaction(1_706_745_600_000, |s, limit, _| {
            s.used_ms = limit - 4000;
            Ok(())
        })
        .unwrap();
    let mut children = Vec::new();
    for _ in 0..12 {
        children.push(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "gateway::usage::tests::process_reservation_child",
                    "--ignored",
                ])
                .env("JCODE_USAGE_TEST_STORE", dir.path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
    }
    let successes = children
        .iter_mut()
        .map(|child| child.wait().unwrap().success())
        .filter(|success| *success)
        .count();
    assert_eq!(successes, 4);
}

#[tokio::test]
async fn running_turn_is_dropped_at_remaining_allowance_and_cancel_refunds() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = TenantContext::remote(
        crate::TenantId::remote("test").unwrap(),
        dir.path(),
        "http://127.0.0.1:1",
        crate::SecretString::new("test"),
    )
    .unwrap();
    let ledger = Store(ctx.store().clone());
    ledger
        .transaction(now_ms().unwrap(), |s, limit, _| {
            s.used_ms = limit - 25;
            Ok(())
        })
        .unwrap();
    struct Dropped<'a>(&'a std::sync::atomic::AtomicBool);
    impl Drop for Dropped<'_> {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let dropped = std::sync::atomic::AtomicBool::new(false);
    let result: Result<()> = meter(&ctx, async {
        let _guard = Dropped(&dropped);
        std::future::pending().await
    })
    .await;
    assert!(result.unwrap_err().downcast_ref::<Exhausted>().is_some());
    assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
    ledger
        .transaction(now_ms().unwrap(), |s, _, _| {
            s.used_ms = 0;
            Ok(())
        })
        .unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task_ctx = ctx.clone();
    let task = tokio::spawn(async move {
        meter(&task_ctx, async move {
            let _ = started_tx.send(());
            std::future::pending::<Result<()>>().await
        })
        .await
    });
    started_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    ledger
        .transaction(now_ms().unwrap(), |s, _, _| {
            assert!(s.used_ms >= 10 && s.used_ms < 500, "{}", s.used_ms);
            Ok(())
        })
        .unwrap();
}

#[test]
fn trusted_operator_override_allows_higher_tenant_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    store(&path)
        .transaction(1_706_745_600_000, |s, _, _| {
            s.used_ms = DEFAULT_LIMIT_MS;
            Ok(())
        })
        .unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gateway::usage::tests::process_reservation_child",
            "--ignored",
        ])
        .env("JCODE_USAGE_TEST_STORE", &path)
        .env("JCODE_SERVERLESS_TENANT_HOURS", r#"{"upgraded":100}"#)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    // A different tenant's override must not upgrade this ledger.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gateway::usage::tests::process_reservation_child",
            "--ignored",
        ])
        .env("JCODE_USAGE_TEST_STORE", &path)
        .env("JCODE_SERVERLESS_TENANT_HOURS", r#"{"other":100}"#)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10));
}

#[test]
fn verified_allowance_persists_upgrades_and_downgrades_without_resetting_usage() {
    let dir = tempfile::tempdir().unwrap();
    let tenant = crate::TenantId::remote("verified-test").unwrap();
    let tenant_store = crate::TenantStore::for_tenant(dir.path(), tenant.clone()).unwrap();
    let ledger_path = tenant_store.root().join("serverless-usage");
    let now = 1_706_745_600_000;
    Store(tenant_store.clone())
        .transaction(now, |s, _, _| {
            s.used_ms = DEFAULT_LIMIT_MS;
            Ok(())
        })
        .unwrap();
    assert!(Store(tenant_store.clone()).reserve(now).is_err());
    set_verified_allowance(&tenant_store, Some(100 * 3600)).unwrap();
    // A fresh store instance, as on another process or restart, sees the upgrade.
    let reloaded = crate::TenantStore::for_tenant(dir.path(), tenant).unwrap();
    Store(reloaded.clone())
        .transaction(now, |s, limit, _| {
            assert_eq!(limit, 100 * 3_600_000);
            assert_eq!(s.used_ms, DEFAULT_LIMIT_MS);
            Ok(())
        })
        .unwrap();
    assert!(Store(tenant_store.clone()).reserve(now).is_ok());
    set_verified_allowance(&reloaded, Some(50 * 3600)).unwrap();
    let error = Store(tenant_store.clone()).reserve(now).unwrap_err();
    let exhausted = error.downcast_ref::<Exhausted>().unwrap();
    assert_eq!(exhausted.limit_seconds, 180_000.0);
    assert_eq!(exhausted.used_seconds, 180_001.0);
    set_verified_allowance(&reloaded, None).unwrap();
    assert!(!ledger_path.join("verified_allowance.json").exists());
    assert!(Store(tenant_store.clone()).reserve(now).is_err());
    set_verified_allowance(&reloaded, None).unwrap(); // idempotent removal
}

#[test]
fn verified_allowance_floor_tenant_isolation_and_local_exclusion() {
    let dir = tempfile::tempdir().unwrap();
    let a =
        crate::TenantStore::for_tenant(dir.path(), crate::TenantId::remote("a").unwrap()).unwrap();
    let b =
        crate::TenantStore::for_tenant(dir.path(), crate::TenantId::remote("b").unwrap()).unwrap();
    set_verified_allowance(&a, Some(100 * 3600)).unwrap();
    for (tenant, expected) in [(&a, 100), (&b, 50)] {
        Store(tenant.clone())
            .transaction(0, |_, limit, _| {
                assert_eq!(limit, expected * 3_600_000);
                Ok(())
            })
            .unwrap();
    }
    set_verified_allowance(&a, Some(0)).unwrap();
    Store(a.clone())
        .transaction(0, |_, limit, _| {
            assert_eq!(limit, DEFAULT_LIMIT_MS);
            Ok(())
        })
        .unwrap();
    let local_root = dir.path().join("local");
    let local = crate::TenantStore::local(local_root.clone());
    assert!(set_verified_allowance(&local, Some(100 * 3600)).is_err());
    assert!(!local_root.exists());
}

#[test]
fn malformed_verified_allowance_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let tenant =
        crate::TenantStore::for_tenant(dir.path(), crate::TenantId::remote("bad").unwrap())
            .unwrap();
    set_verified_allowance(&tenant, Some(100 * 3600)).unwrap();
    let ledger_path = tenant.root().join("serverless-usage");
    std::fs::write(ledger_path.join("verified_allowance.json"), b"corrupt").unwrap();
    assert!(
        Store(tenant.clone())
            .reserve(0)
            .unwrap_err()
            .to_string()
            .contains("trusted verified allowance")
    );
}

#[cfg(unix)]
#[test]
fn foreign_ledger_directory_cannot_receive_allowance_or_debit() {
    let root = tempfile::tempdir().unwrap();
    let store = |id| {
        crate::TenantStore::for_tenant(root.path(), crate::TenantId::remote(id).unwrap()).unwrap()
    };
    let a = store("a");
    let b = store("b");
    set_verified_allowance(&b, Some(360000)).unwrap();
    let original = b.read_scoped(ALLOWANCE).unwrap();
    std::fs::create_dir(a.root()).unwrap();
    std::os::unix::fs::symlink(
        b.root().join("serverless-usage"),
        a.root().join("serverless-usage"),
    )
    .unwrap();
    assert!(set_verified_allowance(&a, None).is_err());
    assert!(Store(a).reserve(0).is_err());
    assert_eq!(b.read_scoped(ALLOWANCE).unwrap(), original);
    assert!(b.read_optional(LEDGER).unwrap().is_none());
}
