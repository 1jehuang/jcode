//! No system manager, network, installed binary or real credential is involved.
use super::super::{Access, Frame, LOGIN_INTERVAL, Lease, SERVERLESS_URL_ENV, catalog};
use super::*;
use crate::auth::test_sandbox::AuthTestSandbox;
use jcode_env::EnvVarGuard as Env;
use serde_json::json;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::time::{Duration, SystemTime};
use tokio::time::timeout;

const LOGIN: &str = "JCODE_ACCOUNT_ID=owner-a\nJCODE_API_KEY=fake-test-only\n";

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
    let allow = |expires| {
        Access {
            device: &device,
            lease: Lease::SignedIn {
                login: &login,
                expires,
            },
        }
        .admit(&request)
    };
    let expires = SystemTime::now() + Duration::from_secs(60);
    allow(expires)?;
    assert!(allow(SystemTime::UNIX_EPOCH).is_err());
    for changed in [
        LOGIN.replace("owner-a", "owner-b"),
        LOGIN.replace("fake-test-only", "rotated"),
        String::new(),
    ] {
        fs::write(&f.account, changed)?;
        assert!(f.install.authorize().is_err());
        assert!(allow(expires).is_err());
        assert!(timeout(LOGIN_INTERVAL * 2, login.monitor()).await?.is_err());
    }
    fs::write(&f.account, LOGIN)?;
    allow(expires)?;
    assert!(f.install.disable(|_| false).is_err(), "manager offline");
    assert!(allow(expires).is_err());
    assert!(f.install.authorize().is_err());
    assert!(timeout(LOGIN_INTERVAL * 2, login.monitor()).await?.is_err());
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
