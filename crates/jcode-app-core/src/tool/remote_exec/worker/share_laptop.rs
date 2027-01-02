//! Explicit Linux opt-in. The unit holds no credentials or project input. Each
//! service start independently matches the saved local login to the private pin.
use super::{Device, DeviceScope, Login, SIGN_IN, SIGN_IN_CHANGED};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const SERVICE: &str = "jcode-laptop.service";
const DISABLE: &str = "Run `jcode server laptop disable` to revoke access.";
const REVOKED: &str = "Laptop sharing is not enabled or the enrollment has changed.";
// %h is resolved by the user manager. Never interpolate even an escaped CLI
// argument here. Expected failures (logout, authorization denial, bad request)
// exit 1 and must not trigger a restart loop.
const UNIT: &str = "[Unit]
Description=Jcode laptop access for the enrolled account
ConditionPathExists=%h/.jcode/builds/laptop/owner.json

[Service]
Type=exec
ExecStart=%h/.jcode/builds/laptop/jcode server laptop run
WorkingDirectory=%h
UnsetEnvironment=JCODE_API_KEY JCODE_ACCOUNT_ID JCODE_HOME XDG_CONFIG_HOME
NoNewPrivileges=yes
UMask=0077
Restart=on-failure
RestartPreventExitStatus=1
RestartSec=10

[Install]
WantedBy=default.target
";

fn systemctl(args: &[&str]) -> bool {
    jcode_env::command("/usr/bin/systemctl")
        .args(["--user", "--no-ask-password", "--no-pager", "--quiet"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    // A rapid disable + re-enable must not revive a previous socket.
    generation: [u8; 16],
    tenant: String,
    key_hash: [u8; 32],
    name: String,
    workdir: String,
}

impl Enrollment {
    fn read(path: &Path) -> Result<Self> {
        let parent = path.parent().context(REVOKED)?;
        let dir = fs::symlink_metadata(parent).map_err(|_| anyhow::anyhow!(REVOKED))?;
        ensure!(
            dir.is_dir()
                && dir.uid() == jcode_sys::geteuid()
                && dir.mode() & 0o077 == 0
                && parent.canonicalize().is_ok_and(|actual| actual == parent),
            "{REVOKED}"
        );
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| anyhow::anyhow!(REVOKED))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.uid() == jcode_sys::geteuid()
                && meta.mode() & 0o077 == 0
                && meta.len() < 16 * 1024,
            "{REVOKED}"
        );
        // Never load a .bak or include the contents in a parse error.
        serde_json::from_reader(BufReader::new(file.take(16 * 1024)))
            .map_err(|_| anyhow::anyhow!(REVOKED))
    }
}

pub(super) struct Consent {
    path: PathBuf,
    expected: Enrollment,
}

impl Consent {
    pub(super) fn check(&self) -> Result<()> {
        ensure!(Enrollment::read(&self.path)? == self.expected, "{REVOKED}");
        Ok(())
    }
}

fn saved_login() -> Result<Login> {
    let (login, _) = Login::load()?;
    ensure!(login.saved, "{SIGN_IN}");
    Ok(login)
}

struct Installation {
    home: PathBuf,
    dir: PathBuf,
    unit: PathBuf,
}

impl Installation {
    fn at(home: PathBuf) -> Self {
        Self {
            dir: home.join(".jcode/builds/laptop"),
            unit: home.join(".config/systemd/user").join(SERVICE),
            home,
        }
    }

    fn local() -> Result<Self> {
        let home = jcode_env::home_dir().context("No local home directory")?;
        ensure!(
            jcode_sys::geteuid() != 0 && home.is_absolute() && home.canonicalize()? == home,
            "Laptop sharing requires a local non-root Linux user"
        );
        // A sandbox must never install into the real systemd user manager.
        ensure!(
            jcode_env::var_os("JCODE_HOME").is_none()
                && crate::storage::app_config_dir()? == home.join(".config/jcode"),
            "Run `jcode server laptop` with your normal home and config directories (no JCODE_HOME override)"
        );
        Ok(Self::at(home))
    }

    fn pin(&self) -> PathBuf {
        self.dir.join("owner.json")
    }

    fn binary(&self) -> PathBuf {
        self.dir.join("jcode")
    }

    fn managed_unit(&self) -> Result<bool> {
        if !self.unit.try_exists()? {
            return Ok(false);
        }
        let meta = fs::symlink_metadata(&self.unit)?;
        Ok(meta.is_file()
            && meta.uid() == jcode_sys::geteuid()
            && meta.len() == UNIT.len() as u64
            && self.unit.canonicalize()? == self.unit
            && fs::read(&self.unit)? == UNIT.as_bytes())
    }

    fn validate_binary(&self, exe: &Path) -> Result<()> {
        let meta = fs::symlink_metadata(exe)?;
        let versions = self.home.join(".jcode/builds/versions");
        ensure!(
            exe.file_name().is_some_and(|name| name == "jcode")
                && exe.parent().and_then(Path::parent) == Some(versions.as_path())
                && exe.canonicalize()? == exe
                && meta.is_file()
                && meta.uid() == jcode_sys::geteuid()
                && meta.mode() & 0o100 != 0
                && meta.mode() & 0o022 == 0,
            "Enable laptop sharing from an installed ~/.jcode/builds/versions/<version>/jcode binary"
        );
        Ok(())
    }

    fn authorize(&self) -> Result<(Device, Login)> {
        let path = self.pin();
        let expected = Enrollment::read(&path)?;
        let mut login = saved_login()?;
        ensure!(
            expected.tenant == login.tenant && expected.key_hash == login.key_hash,
            "{SIGN_IN_CHANGED}"
        );
        let device = Device::scoped(
            Some(expected.name.clone()),
            Some(expected.workdir.clone().into()),
            DeviceScope::Owner,
        )?;
        ensure!(expected.workdir == device.workdir, "{REVOKED}");
        login.consent = Some(Consent { path, expected });
        Ok((device, login))
    }

    fn enable(
        &self,
        exe: &Path,
        name: String,
        workdir: Option<PathBuf>,
        mut ctl: impl FnMut(&[&str]) -> bool,
    ) -> Result<()> {
        let login = saved_login()?;
        let device = Device::scoped(
            Some(name),
            Some(workdir.unwrap_or_else(|| self.home.clone())),
            DeviceScope::Owner,
        )?;
        self.validate_binary(exe)?;
        let enrollment = Enrollment {
            generation: rand::random(),
            tenant: login.tenant,
            key_hash: login.key_hash,
            name: device.name.clone(),
            workdir: device.workdir.clone(),
        };
        eprintln!("{}", device.warning());
        let units = self
            .unit
            .parent()
            .context("Missing systemd user unit directory")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(units)?;
        ensure!(
            units.canonicalize()? == units,
            "Refusing a redirected systemd unit directory"
        );
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&self.dir)
            .with_context(|| {
                format!("Laptop service directory unavailable or already installed. {DISABLE}")
            })?;
        let mut created_unit = false;
        let result = (|| -> Result<()> {
            // Pin the immutable image even if version GC removes the original
            // directory. No PATH lookup, launcher change or automatic updates.
            fs::hard_link(exe, self.binary())
                .context("Could not pin the installed jcode binary")?;
            let mut unit = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.unit)
                .context("Refusing to replace an existing systemd user unit")?;
            created_unit = true;
            unit.write_all(UNIT.as_bytes())?;
            unit.sync_all()?;
            crate::storage::write_json_secret(&self.pin(), &enrollment)?;
            self.authorize()?;
            ensure!(
                ctl(&["daemon-reload"]) && ctl(&["enable", "--now", SERVICE]),
                "Could not start the systemd user service. Check `systemctl --user status jcode-laptop.service`."
            );
            Ok(())
        })();
        if let Err(error) = result {
            // Revoke first. A failed step must not skip later cleanup, and
            // reporting an incomplete rollback must preserve the start error.
            let mut clean = remove_if_present(&self.pin()).is_ok();
            if created_unit {
                clean &= ctl(&["disable", "--now", SERVICE]);
                clean &= remove_if_present(&self.unit).is_ok();
                clean &= ctl(&["daemon-reload"]);
            }
            clean &= remove_if_present(&self.binary()).is_ok();
            clean &= fs::remove_dir(&self.dir).is_ok();
            if !clean {
                return Err(error.context(format!("Laptop service cleanup incomplete. {DISABLE}")));
            }
            return Err(error);
        }
        Ok(())
    }

    fn disable(&self, mut ctl: impl FnMut(&[&str]) -> bool) -> Result<()> {
        // Revoke *before* contacting systemd. This also stops a connected
        // worker when the manager is unreachable or the login is gone.
        if !self.pin().try_exists()? && !self.unit.try_exists()? {
            return Ok(());
        }
        if self.dir.try_exists()? {
            ensure!(
                self.dir.canonicalize()? == self.dir,
                "Refusing a redirected laptop service directory"
            );
            remove_if_present(&self.pin())?;
        }
        let mut reloaded = true;
        if self.unit.try_exists()? {
            ensure!(
                self.managed_unit()?,
                "Enrollment revoked. Refusing to remove an unrelated or modified user unit."
            );
            ensure!(
                ctl(&["disable", "--now", SERVICE]),
                "Enrollment revoked. Retry `jcode server laptop disable` when the systemd user manager is available."
            );
            fs::remove_file(&self.unit)?;
            reloaded = ctl(&["daemon-reload"]);
        }
        remove_if_present(&self.binary())?;
        if self.dir.try_exists()? {
            fs::remove_dir(&self.dir)
                .context("Enrollment revoked. Could not remove laptop service directory")?;
        }
        ensure!(
            reloaded,
            "Enrollment revoked. Could not reload systemd user services. Run systemctl --user daemon-reload."
        );
        Ok(())
    }

    fn status(&self, mut ctl: impl FnMut(&[&str]) -> bool) -> Result<String> {
        if !self.pin().try_exists()? {
            if self.managed_unit()? {
                return Ok("Laptop access revoked. Run `jcode server laptop disable` to finish service cleanup.".into());
            }
            return Ok("Laptop sharing disabled.".into());
        }
        let Ok((device, _)) = self.authorize() else {
            return Ok(format!(
                "Laptop enrollment, directory or saved login no longer valid. {DISABLE}"
            ));
        };
        if !self.managed_unit()? || !self.binary().is_file() {
            return Ok(format!(
                "Laptop enrollment present but user service incomplete. {DISABLE}"
            ));
        }
        // No network or stale connected marker. A running process may still
        // be waiting for Wi-Fi or retrying a dropped upgrade.
        let state = if !ctl(&["is-active", SERVICE]) {
            "inactive or unavailable"
        } else if !ctl(&["is-enabled", SERVICE]) {
            "running but not enabled at login"
        } else {
            "enabled and running"
        };
        Ok(format!(
            "Laptop {} enrolled. User service {state}. Cloud connection not checked. {DISABLE}",
            device.name
        ))
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other.map_err(Into::into),
    }
}

pub fn enable(name: String, workdir: Option<PathBuf>) -> Result<()> {
    Installation::local()?.enable(&std::env::current_exe()?, name, workdir, systemctl)?;
    println!(
        "Laptop service enabled. To revoke access: `~/.jcode/builds/laptop/jcode server laptop disable`."
    );
    Ok(())
}

pub fn disable() -> Result<()> {
    Installation::local()?.disable(systemctl)?;
    println!("Laptop sharing disabled.");
    Ok(())
}

pub fn status() -> Result<()> {
    println!("{}", Installation::local()?.status(systemctl)?);
    Ok(())
}

pub async fn run() -> Result<()> {
    let installation = Installation::local()?;
    ensure!(
        std::env::current_exe()? == installation.binary(),
        "Start the enrolled laptop service with systemd --user"
    );
    let (device, login) = installation.authorize()?;
    super::share(device, login).await
}

#[cfg(test)]
#[path = "share_laptop_tests.rs"]
mod tests;
