//! No system manager, external network, installed binary or real credential is involved.
use super::super::{
    Access, Awake, Frame, LOGIN_INTERVAL, Lease, SERVERLESS_URL_ENV, Wire, catalog, http,
};
use super::*;
use crate::auth::test_sandbox::AuthTestSandbox;
use jcode_env::EnvVarGuard as Env;
use jcode_serverless::gateway::{DeviceCheck, DeviceLease};
use serde_json::json;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncReadExt;
use tokio::time::{Instant, timeout};

const LOGIN: &str = "JCODE_ACCOUNT_ID=owner-a\nJCODE_API_KEY=fake-test-only\n";

#[path = "share_roll_tests.rs"]
mod rolling;

struct Fixture {
    install: Installation,
    exe: PathBuf,
    account: PathBuf,
    _env: [Env; 7],
    _home: AuthTestSandbox,
}

impl Fixture {
    fn new() -> Result<Self> {
        let home = AuthTestSandbox::new()?;
        let env = [
            catalog::JCODE_ACCOUNT_ID_ENV,
            catalog::JCODE_API_KEY_ENV,
            catalog::JCODE_API_BASE_ENV,
            SERVERLESS_URL_ENV,
            "JCODE_EXECUTION_ACCOUNT_SHA256",
            "JCODE_MOBILE_EXECUTION",
            "JCODE_SERVERLESS_VAULT_READ_ONLY",
        ]
        .map(Env::remove);
        let install = Installation::at(home.root().canonicalize()?);
        let exe = install.home.join(".jcode/builds/versions/test-build/jcode");
        fs::create_dir_all(exe.parent().unwrap())?;
        fs::write(&exe, b"not a real executable")?;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
        let account = home.env_file_path(catalog::JCODE_ENV_FILE);
        Ok(Self {
            install,
            exe,
            account,
            _env: env,
            _home: home,
        })
    }

    fn enable(&self) -> Result<()> {
        self.install
            .enable(&self.exe, "laptop".into(), None, |_| true)
    }
}

#[test]
fn only_saved_production_login_and_installed_image_can_enroll() -> Result<()> {
    let f = Fixture::new()?;
    assert!(Installation::local().is_err()); // do not touch the real manager from a sandbox
    assert!(f.install.authorize().is_err());
    assert!(f.enable().is_err());
    let _id = Env::set(catalog::JCODE_ACCOUNT_ID_ENV, "owner-a");
    let _key = Env::set(catalog::JCODE_API_KEY_ENV, "fake-test-only");
    assert!(
        f.enable().is_err(),
        "environment alone is not a saved login"
    );
    let _base = Env::set(catalog::JCODE_API_BASE_ENV, catalog::DEFAULT_JCODE_API_BASE);
    fs::write(
        &f.account,
        format!("{LOGIN}JCODE_API_BASE=https://other.invalid\n"),
    )?;
    assert!(
        f.enable().is_err(),
        "env must not mask a non-production account"
    );
    fs::write(&f.account, LOGIN)?;
    assert!(f.install.authorize().is_err(), "login is not consent");
    let scratch = f.install.home.join("scratch/jcode");
    fs::create_dir(scratch.parent().unwrap())?;
    fs::hard_link(&f.exe, &scratch)?;
    assert!(f.install.validate_binary(&scratch).is_err());
    fs::remove_file(&f.exe)?;
    symlink(&scratch, &f.exe)?;
    assert!(f.enable().is_err());
    assert!(!f.install.dir.exists() && !f.install.unit.exists());
    Ok(())
}

#[test]
fn fixed_unit_is_private_secret_free_and_independent_of_launcher_and_version_gc() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    let workdir = f.install.home.join("work %h $HOME \"test\" \\repo");
    fs::create_dir(&workdir)?;
    let mut calls = Vec::new();
    f.install.enable(
        &f.exe,
        "personal-device".into(),
        Some(workdir.clone()),
        |args| {
            calls.push(args.join(" "));
            true
        },
    )?;
    assert_eq!(
        calls,
        ["daemon-reload", "enable --now jcode-laptop.service"]
    );
    let unit = fs::read_to_string(&f.install.unit)?;
    assert_eq!(
        unit.lines()
            .filter(|s| s.starts_with("ExecStart="))
            .collect::<Vec<_>>(),
        ["ExecStart=%h/.jcode/builds/laptop/jcode server laptop run"]
    );
    assert!(unit.contains("NoNewPrivileges=yes") && unit.contains("WantedBy=default.target"));
    for text in [
        "owner-a",
        "fake-test-only",
        "personal-device",
        workdir.to_str().unwrap(),
    ] {
        assert!(!unit.contains(text));
    }
    assert!(!fs::read_to_string(f.install.pin())?.contains("fake-test-only"));
    assert_eq!(fs::metadata(&f.install.dir)?.mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(f.install.pin())?.mode() & 0o777, 0o600);
    assert_eq!(
        fs::metadata(f.install.binary())?.ino(),
        fs::metadata(&f.exe)?.ino()
    );
    assert!(f.enable().is_err(), "never replace an existing enrollment");
    fs::remove_file(&f.exe)?;
    assert!(f.install.binary().is_file());
    let (device, _) = f.install.authorize()?;
    assert_eq!(device.scope, DeviceScope::Owner);
    assert_eq!(device.workdir, workdir.to_str().unwrap());
    assert!(device.warning().contains("jcode server laptop disable"));
    fs::remove_file(&f.account)?;
    f.install.disable(|args| {
        assert!(!f.install.pin().exists());
        calls.push(args.join(" "));
        true
    })?;
    assert_eq!(
        calls[2..],
        ["disable --now jcode-laptop.service", "daemon-reload"]
    );
    assert!(!f.install.dir.exists() && !f.install.unit.exists());
    f.install.disable(|_| panic!("already disabled"))?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn owner_and_key_persist_across_restart_and_are_rechecked_before_each_call() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    f.enable()?;
    let (device, login) = f.install.authorize()?;
    let request: Frame = serde_json::from_value(json!({
        "type":"call", "id":1, "name":"read", "input":{}, "message_id":"m", "tool_call_id":"t",
        "session_id":"owner-a::owner::native", "working_dir":device.workdir,
    }))?;
    let check = |expires, awake| {
        Access {
            device: &device,
            lease: Lease::SignedIn {
                login: &login,
                permission: DeviceLease::new(expires, true),
                awake,
            },
        }
        .admit(&request)
    };
    let allow = |expires| check(expires, Awake::default());
    let expires = SystemTime::now() + Duration::from_secs(60);
    allow(expires)?;
    assert!(allow(SystemTime::UNIX_EPOCH).is_err());
    let resumed = Awake(Some((
        Instant::now(),
        SystemTime::now() - Duration::from_secs(30),
    )));
    assert!(check(expires, resumed).is_err());
    timeout(LOGIN_INTERVAL * 2, login.monitor(resumed)).await??;
    for changed in [
        LOGIN.replace("owner-a", "owner-b"),
        LOGIN.replace("fake-test-only", "rotated"),
        String::new(),
    ] {
        fs::write(&f.account, changed)?;
        assert!(f.install.authorize().is_err());
        assert!(allow(expires).is_err());
        assert!(
            timeout(LOGIN_INTERVAL * 2, login.monitor(Awake::default()))
                .await?
                .is_err()
        );
    }
    fs::write(&f.account, LOGIN)?;
    allow(expires)?;
    assert!(f.install.disable(|_| false).is_err(), "manager offline");
    assert!(
        f.install
            .status(|_| panic!("revoked"))?
            .contains("finish service cleanup")
    );
    assert!(allow(expires).is_err());
    assert!(f.install.authorize().is_err());
    assert!(
        timeout(LOGIN_INTERVAL * 2, login.monitor(Awake::default()))
            .await?
            .is_err()
    );
    f.install.disable(|_| true)?;
    f.enable()?;
    f.install.authorize()?;
    assert!(
        allow(expires).is_err(),
        "re-enable must not revive the old lease"
    );
    Ok(())
}

#[test]
fn offline_status_distinguishes_local_service_from_cloud_connectivity() -> Result<()> {
    let f = Fixture::new()?;
    assert!(
        f.install
            .status(|_| panic!("disabled"))?
            .contains("disabled")
    );
    fs::write(&f.account, LOGIN)?;
    f.enable()?;
    let active = f.install.status(|_| true)?;
    assert!(
        active.contains("enabled and running") && active.contains("Cloud connection not checked")
    );
    assert!(!active.contains("owner-a") && !active.contains("fake-test-only"));
    assert!(f.install.status(|_| false)?.contains("inactive"));
    assert!(
        f.install
            .status(|args| args[0] == "is-active")?
            .contains("not enabled at login")
    );
    fs::set_permissions(&f.install.dir, fs::Permissions::from_mode(0o755))?;
    assert!(f.install.authorize().is_err());
    fs::set_permissions(&f.install.dir, fs::Permissions::from_mode(0o700))?;
    let saved = f.install.dir.join("owner.bak");
    fs::rename(f.install.pin(), &saved)?;
    symlink(&saved, f.install.pin())?;
    assert!(
        f.install
            .status(|_| panic!("invalid"))?
            .contains("no longer valid")
    );
    assert!(f.install.authorize().is_err());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn owner_recovers_after_network_loss_and_drops_idle_worker_on_revocation() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    f.enable()?;
    let (device, login) = f.install.authorize()?;
    let (first, first_stream) = tokio::io::duplex(256);
    let (second, second_stream) = tokio::io::duplex(256);
    let mut streams = [first_stream, second_stream].into_iter();
    let (ready, connected) = tokio::sync::oneshot::channel();
    let mut signal = Some(ready);
    let mut attempts = 0;
    let worker = device.run(&login, async |_, _| {
        attempts += 1;
        match attempts {
            1 => Err(http::Failure::Conflict), // the pre-suspend socket still owns this name
            2 => Err(http::Failure::Retry),
            3 => Ok((
                streams.next().unwrap(),
                Wire::FormV1,
                DeviceLease::new(SystemTime::now() + Duration::from_secs(5), false),
            )),
            4 => {
                signal.take().unwrap().send(()).unwrap();
                Ok((
                    streams.next().unwrap(),
                    Wire::Json,
                    DeviceLease::new(SystemTime::now() + Duration::from_secs(60), false),
                ))
            }
            _ => panic!("retried after revocation"),
        }
    });
    let revoke = async {
        connected.await.unwrap();
        tokio::task::yield_now().await;
        fs::remove_file(f.install.pin()).unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(25), async {
        tokio::join!(worker, revoke)
    })
    .await?;
    assert_eq!(result.unwrap_err().to_string(), REVOKED);
    assert_eq!(attempts, 4);
    for mut peer in [first, second] {
        assert_eq!(timeout(LOGIN_INTERVAL, peer.read(&mut [0u8])).await??, 0);
    }
    Ok(())
}

#[tokio::test]
async fn renewal_preserves_the_running_shell_its_receipt_and_the_next_rpc() -> Result<()> {
    use tokio::io::{AsyncWriteExt, BufReader};
    use tokio::sync::Notify;
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    f.enable()?;
    let (device, login) = f.install.authorize()?;
    let (peer, worker) = tokio::io::duplex(8192);
    let mut peer = BufReader::new(peer);
    let wire = Wire::FormV1;
    let session = "owner-a::owner::turn";
    let lease = DeviceLease::new(SystemTime::now() + Duration::from_secs(10), true);
    let epoch = uuid::Uuid::new_v4();
    device.receipts.connected(epoch, lease.clone(), true);
    let confirm = Notify::new();
    let serving =
        device.serve_authorized(worker, wire, &login, Awake::default(), &lease, || async {
            confirm.notified().await;
            DeviceCheck::Confirmed(SystemTime::now() + Duration::from_secs(3600))
        });
    let exercise = async {
        let mut bytes = Vec::new();
        let call: Frame = serde_json::from_value(json!({
            "type":"call", "name":"bash", "id":12, "message_id":"m", "tool_call_id":"once",
            "session_id":session, "working_dir":device.workdir,
            "input":{"command":"printf x >> started; while [ ! -e finish ]; do sleep 0.02; done; printf confirmed; exit 7"}
        }))?;
        wire.encode(&call, &mut bytes)?;
        peer.write_all(&bytes).await?;
        while !f.install.home.join("started").is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Control I/O must not block ordinary traffic on the active socket.
        wire.encode(&Frame::EnvPing { id: 13 }, &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(matches!(
            wire.read(&mut peer).await?,
            Some(Frame::EnvPong { id: 13 })
        ));
        confirm.notify_one();
        while lease.remaining() < Duration::from_secs(600) {
            tokio::task::yield_now().await;
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(11)).await;
        tokio::time::resume();
        assert_eq!(device.receipts.origin(), Some(epoch));
        fs::write(f.install.home.join("finish"), b"")?;
        assert!(
            matches!(wire.read(&mut peer).await?, Some(Frame::Result { id:12, output, metadata: Some(m), .. }) if output.contains("confirmed") && m["exit_code"] == 7)
        );
        wire.encode(&Frame::EnvPing { id: 14 }, &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(matches!(
            wire.read(&mut peer).await?,
            Some(Frame::EnvPong { id: 14 })
        ));
        assert_eq!(fs::read(f.install.home.join("started"))?, b"x");
        peer.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(30), async {
        tokio::try_join!(serving, exercise)
    })
    .await??;
    Ok(())
}

#[test]
fn failed_manager_cleanup_is_reported_without_leaving_local_consent() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    let error = f
        .install
        .enable(&f.exe, "laptop".into(), None, |_| false)
        .unwrap_err();
    let report = format!("{error:#}");
    assert!(report.contains("cleanup incomplete") && report.contains("Could not start"));
    assert!(!f.install.dir.exists() && !f.install.unit.exists());
    f.enable()?;
    let error = f
        .install
        .disable(|args| args[0] != "daemon-reload")
        .unwrap_err();
    assert!(error.to_string().contains("Enrollment revoked"));
    assert!(!f.install.dir.exists() && !f.install.unit.exists());
    Ok(())
}

#[test]
fn failed_activation_never_leaves_consent_or_clobbers_another_unit() -> Result<()> {
    let f = Fixture::new()?;
    fs::write(&f.account, LOGIN)?;
    assert!(
        f.install
            .enable(&f.exe, "laptop".into(), None, |args| args[0] != "enable")
            .is_err()
    );
    assert!(!f.install.pin().exists() && !f.install.binary().exists() && !f.install.unit.exists());
    fs::write(&f.install.unit, b"unrelated user unit")?;
    assert!(f.enable().is_err());
    assert!(
        f.install
            .disable(|_| panic!("must not control an unrelated service"))
            .is_err()
    );
    assert_eq!(fs::read(&f.install.unit)?, b"unrelated user unit");
    assert!(!f.install.pin().exists());
    Ok(())
}
