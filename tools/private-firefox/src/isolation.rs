//! Never connect to the agent's display, account, D-Bus, or profile. This is
//! designed to run under the dedicated unit, not as a child of a Jcode tool.
use crate::{display::Display, origin::Inspector, transport};
use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub const STATE: &str = "/var/lib/jcode-private-firefox";
const ACCOUNT: &str = "jcode-private";

pub fn account() -> Result<()> {
    let uid = rustix::process::getuid();
    ensure!(
        !uid.is_root() && uid == rustix::process::geteuid(),
        "run under the dedicated unprivileged account"
    );
    let users = fs::read_to_string("/etc/passwd")?;
    let mut entries = users
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .filter(|u| u.len() == 7 && u[2].parse::<u32>().ok() == Some(uid.as_raw()));
    ensure!(
        entries
            .next()
            .is_some_and(|u| u[0] == ACCOUNT && u[5] == STATE)
            && entries.next().is_none(),
        "requires a separate jcode-private account"
    );
    secure_dir(Path::new(STATE))?;
    Ok(())
}

fn secure_dir(path: &Path) -> Result<()> {
    let s = fs::symlink_metadata(path)?;
    ensure!(
        s.is_dir() && s.uid() == rustix::process::getuid().as_raw() && s.mode() & 0o077 == 0,
        "private directory must be owner-only"
    );
    Ok(())
}

pub fn exclusive(state: &Path) -> Result<File> {
    let lock = File::open(state)?;
    lock.try_lock()
        .context("stop the private browser service before pairing or revoking")?;
    Ok(lock)
}

/// A foreground child of the service. The systemd control group also owns all
/// children in case the parent itself is killed.
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn isolated(path: &str, home: &Path, run: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home)
        .env("USER", ACCOUNT)
        .env("LANG", "C.UTF-8")
        .env("XDG_RUNTIME_DIR", run)
        .current_dir(home)
        .stdin(Stdio::null());
    cmd
}

// Install a wildcard FamilyWild cookie *before* Xvfb chooses a free display.
// Some xvfb-run versions start a reachable display before creating a cookie.
fn xauthority(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&[0xff, 0xff, 0, 0, 0, 0])?; // any local address, display chosen by Xvfb
    for bytes in [&b"MIT-MAGIC-COOKIE-1"[..], &transport::random::<16>()?] {
        file.write_all(&(bytes.len() as u16).to_be_bytes())?;
        file.write_all(bytes)?;
    }
    Ok(())
}

pub fn launch(state: &Path) -> Result<()> {
    let home = state.join("firefox-home");
    fs::create_dir_all(&home)?;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700))?;
    secure_dir(&home)?;
    let runtime = tempfile::Builder::new()
        .prefix("display-")
        .tempdir_in(state)?;
    let run = runtime.path();
    fs::set_permissions(run, fs::Permissions::from_mode(0o700))?;
    let auth = run.join("Xauthority");
    xauthority(&auth)?;
    let mut xvfb = ChildGuard(
        isolated("/usr/bin/Xvfb", &home, run)
            .arg("-auth")
            .arg(&auth)
            .args([
                "-nolisten",
                "tcp",
                "-noreset",
                "-screen",
                "0",
                "800x1040x24",
                "-displayfd",
                "1",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .context("launch Xvfb")?,
    );
    let mut number = String::new();
    BufReader::new(xvfb.0.stdout.take().context("display pipe")?).read_line(&mut number)?;
    let display = format!(
        ":{}",
        number
            .trim()
            .parse::<u16>()
            .context("private display failed")?
    );
    let mut check = isolated("/usr/bin/xset", &home, run);
    check
        .arg("q")
        .env("DISPLAY", &display)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ensure!(
        !check.env("XAUTHORITY", "/dev/null").status()?.success()
            && check.env("XAUTHORITY", &auth).status()?.success(),
        "private display authentication failed"
    );
    let mut child = isolated("/usr/bin/dbus-run-session", &home, run);
    child
        .env("DISPLAY", display)
        .env("XAUTHORITY", auth)
        .env("GDK_BACKEND", "x11")
        .env("GIO_USE_VFS", "local")
        .env("GTK_USE_PORTAL", "0")
        .env("MOZ_ENABLE_WAYLAND", "0")
        .env("MOZ_CRASHREPORTER_DISABLE", "1")
        .env("GNOME_ACCESSIBILITY", "1")
        .env("GTK_MODULES", "gail:atk-bridge")
        .arg("--")
        .arg(env::current_exe()?)
        .arg("run-display")
        .args(env::args_os().skip(2));
    ensure!(child.status()?.success(), "private browser exited");
    Ok(())
}

fn component(program: &str, address: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("AT_SPI_BUS_ADDRESS", address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

pub struct Browser {
    pub display: Display,
    pub inspector: Inspector,
    firefox: ChildGuard,
    _registry: ChildGuard,
}

pub enum Start<'a> {
    Blank,
    Host(&'a str),
    Item(crate::product::Product<'a>),
}

impl Browser {
    #[allow(
        clippy::disallowed_methods,
        reason = "dedicated process must use its own environment, never an agent overlay"
    )]
    pub fn start(visit: Start<'_>) -> Result<Self> {
        let start = match visit {
            Start::Host(host) if crate::wire::valid_host(host) => format!("https://{host}/"),
            Start::Item(item) => item.listing().context("not a public listing")?,
            Start::Blank => "about:blank".to_owned(),
            _ => anyhow::bail!("invalid start host"),
        };
        let home = PathBuf::from(STATE).join("firefox-home");
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("no private runtime")?);
        ensure!(
            runtime.parent() == Some(Path::new(STATE))
                && env::var_os("HOME").as_deref() == Some(home.as_os_str())
                && env::var_os("XAUTHORITY").as_deref()
                    == Some(runtime.join("Xauthority").as_os_str()),
            "use the dedicated launcher"
        );
        secure_dir(&runtime)?;
        secure_dir(&home)?;
        let profile = home.join("profile");
        fs::create_dir_all(&profile)?;
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700))?;
        secure_dir(&profile)?;
        fs::write(profile.join("user.js"), include_str!("private-prefs.js"))?;
        let address = env::var("DBUS_SESSION_BUS_ADDRESS")?;
        ensure!(address.starts_with("unix:"), "not a private session bus");
        let registry = [
            "/usr/lib/at-spi2-registryd",
            "/usr/libexec/at-spi2-registryd",
            "/usr/lib/at-spi2-core/at-spi2-registryd",
        ]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .context("install at-spi2-core")?;
        let registry = ChildGuard(component(registry, &address).spawn()?);
        let firefox = ChildGuard(
            component("/usr/bin/firefox", &address)
                .args(["--no-remote", "--new-instance", "--profile"])
                .arg(&profile)
                .args(["--width", "800", "--height", "1040", &start])
                .spawn()?,
        );
        let display = Display::connect(firefox.0.id())?;
        let inspector = Inspector::connect(&address, firefox.0.id())?;
        Ok(Self {
            display,
            inspector,
            firefox,
            _registry: registry,
        })
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Never keep a filled page or unlocked extension running after the
        // authenticated session ends. Allow a short graceful profile flush.
        use rustix::process::{Pid, Signal, kill_process};
        if let Some(pid) = Pid::from_raw(self.firefox.0.id() as i32) {
            let _ = kill_process(pid, Signal::TERM);
            for _ in 0..20 {
                if self.firefox.0.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
