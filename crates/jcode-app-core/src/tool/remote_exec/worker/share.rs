//! Explicit Cloud device sharing. The gateway verifies the
//! account and grant. Independently constrain every request to the user's CLI
//! selection here, before any of the broader reverse-worker RPCs can run.
use super::{Frame, ROUTED, Wire, WorkerLifecycle, serve_worker};
use crate::serverless_client::{DEFAULT_SERVERLESS_URL, SERVERLESS_URL_ENV};
use crate::subscription_catalog as catalog;
use anyhow::{Context, Result, bail, ensure};
use jcode_serverless::gateway::{
    DeviceCheck, DeviceLease, DeviceScope, valid_device_name, valid_mobile_id,
};
use jcode_serverless::{SecretString, TenantId};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use tokio::time::{Instant, sleep, timeout};

#[path = "share_http.rs"]
mod http;
#[cfg(target_os = "linux")]
#[path = "share_laptop.rs"]
pub mod laptop;
#[path = "share_receipts.rs"]
mod receipts;
#[path = "share_roll.rs"]
mod roll;

const SIGN_IN: &str = "Sign in on this computer with `jcode account login` before sharing.";
const SIGN_IN_CHANGED: &str = "Sharing stopped: your Jcode login changed or was removed.";
const LOGIN_INTERVAL: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

// Linux's monotonic clock pauses during suspend. After waking, don't wait for
// TCP keepalive or the old monotonic grant timer, and don't process buffered
// calls from the pre-suspend connection. A forward clock correction is also
// safe to treat as a reason to reconnect, never as a reason to replay work.
#[derive(Clone, Copy, Default)]
struct Awake(Option<(Instant, SystemTime)>);

impl Awake {
    fn resumed(self) -> bool {
        self.0.is_some_and(|(monotonic, wall)| {
            wall.elapsed()
                .is_ok_and(|elapsed| elapsed > monotonic.elapsed() + Duration::from_secs(5))
        })
    }
}

struct Device {
    name: String,
    workdir: String,
    scope: DeviceScope,
    receipts: receipts::Cache,
    slot: Option<roll::Slot>,
}

fn hostname() -> Option<String> {
    let nonempty = |name: String| {
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    };
    #[cfg(target_os = "macos")]
    if let Ok(output) = jcode_env::command("/bin/hostname").output()
        && output.status.success()
    {
        let Ok(name) = String::from_utf8(output.stdout) else {
            return None;
        };
        return nonempty(name);
    }
    // These platform-specific hints are optional. Try the next source if one
    // is absent or unreadable, then require an explicit --name.
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(value) = std::fs::read_to_string(path)
            && let Some(name) = nonempty(value)
        {
            return Some(name);
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(value) = jcode_env::var(key)
            && let Some(name) = nonempty(value)
        {
            return Some(name);
        }
    }
    None
}

impl Device {
    fn new(
        name: Option<String>,
        workdir: Option<PathBuf>,
        session: Option<String>,
        all_chats: bool,
    ) -> Result<Self> {
        let scope = match (session, all_chats) {
            (Some(id), false) if valid_mobile_id(&id) => DeviceScope::Chat(id),
            (None, true) => DeviceScope::AllMobile,
            _ => bail!("Specify either --session <session_exec-...> or --all-chats"),
        };
        Self::scoped(name, workdir, scope)
    }

    fn scoped(name: Option<String>, workdir: Option<PathBuf>, scope: DeviceScope) -> Result<Self> {
        let name = name
            .or_else(hostname)
            .filter(|n| valid_device_name(n))
            .context("Use --name to specify a non-reserved device name, e.g. xps14")?;
        let path = workdir
            .unwrap_or_else(|| PathBuf::from("."))
            .canonicalize()
            .context("Could not resolve the local working directory")?;
        ensure!(path.is_dir(), "--workdir must be a directory");
        let workdir = path
            .to_str()
            .filter(|s| s.len() <= 4096 && s.trim() == *s && !s.chars().any(char::is_control))
            .context("--workdir must be a UTF-8 path that can be sent as an HTTP header")?;
        Ok(Self {
            name,
            workdir: workdir.to_owned(),
            scope,
            receipts: Default::default(),
            slot: None,
        })
    }

    fn warning(&self) -> String {
        let scope = match &self.scope {
            DeviceScope::Chat(id) => id.as_str(),
            DeviceScope::AllMobile => {
                "ALL current and future Cloud chats on your signed-in account"
            }
            DeviceScope::Owner => "ALL current and future Cloud sessions on your signed-in account",
        };
        let stop = if self.scope == DeviceScope::Owner {
            "Starts with your Linux user session. Run `jcode server laptop disable` to stop sharing."
        } else {
            "Press Ctrl-C to stop sharing."
        };
        format!(
            "WARNING: Sharing {} with {scope} gives full local shell access as your user.\n\
             Starting directory: {:?}. This is NOT a sandbox. {stop}",
            self.name, self.workdir
        )
    }

    async fn serve<S>(&self, stream: S, wire: Wire, lease: Lease<'_>) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let access = Access {
            device: self,
            lease,
        };
        let (reader, writer) = tokio::io::split(stream);
        let result = serve_worker(
            reader,
            writer,
            None,
            WorkerLifecycle::default(),
            Some(access),
            wire,
        )
        .await;
        if result
            .as_ref()
            .err()
            .is_none_or(super::transport::link_error)
        {
            self.receipts.disconnected();
        } else {
            self.receipts.clear();
        }
        result
    }

    /// One serving task per registration, not one per authorization period.
    async fn serve_authorized<S, F>(
        &self,
        stream: S,
        wire: Wire,
        login: &Login,
        awake: Awake,
        lease: &DeviceLease,
        check: impl FnMut() -> F + Send,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        F: Future<Output = DeviceCheck> + Send,
    {
        let serving = self.serve(
            stream,
            wire,
            Lease::SignedIn {
                login,
                permission: lease.clone(),
                awake,
            },
        );
        tokio::select! {
            biased;
            denied = lease.maintain(check) => {
                self.receipts.clear();
                if denied && !awake.resumed() {
                    bail!("Jcode Cloud refused device renewal. Check your sign-in.");
                }
                Ok(())
            }
            result = serving => result,
        }
    }

    async fn run<S>(
        &self,
        login: &Login,
        connect: impl AsyncFnMut(&Device, SecretString) -> Result<(S, Wire, DeviceLease), http::Failure>,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let connect = tokio::sync::Mutex::new(connect);
        loop {
            let owner = self.scope == DeviceScope::Owner;
            let awake = Awake(owner.then(|| (Instant::now(), SystemTime::now())));
            tokio::select! {
                biased;
                result = login.monitor(awake) => result?,
                result = roll::supervise(self, login, awake, &connect), if owner => result?,
                result = self.connections(login, awake, &connect), if !owner => result?,
            }
        }
    }

    async fn connections<S>(
        &self,
        login: &Login,
        awake: Awake,
        connect: &tokio::sync::Mutex<
            impl AsyncFnMut(&Device, SecretString) -> Result<(S, Wire, DeviceLease), http::Failure>,
        >,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let mut previously_connected = false;
        let mut backoff = Duration::from_secs(1);
        loop {
            // Do not reuse a grant, even after a short or unsuccessful upgrade.
            let token = login.refresh()?;
            let connection = timeout(Duration::from_secs(30), async {
                connect.lock().await(self, token).await
            })
            .await;
            if awake.resumed() {
                return Ok(());
            }
            // Login verification may outlast a grant. Drop that socket before
            // polling the worker even once and use the usual retry backoff.
            let connection = match connection {
                Ok(Ok((stream, wire, lease))) => {
                    login.refresh()?;
                    Ok((stream, wire, lease))
                }
                Ok(Err(failure)) => Err(failure),
                Err(_) => Err(http::Failure::Retry),
            };
            match connection {
                Ok((stream, wire, lease)) if !lease.remaining().is_zero() => {
                    previously_connected = true;
                    eprintln!(
                        "Connected. Select {} with the env tool in Cloud.",
                        self.name
                    );
                    let connected = Instant::now();
                    let result = self
                        .serve_authorized(stream, wire, login, awake, &lease, || {
                            http::renew(login, awake)
                        })
                        .await;
                    if result.is_err() && lease.remaining().is_zero() && !awake.resumed() {
                        return result;
                    }
                    if let Err(error) = result
                        && !lease.remaining().is_zero()
                        && !awake.resumed()
                        && !super::transport::link_error(&error)
                    {
                        bail!("Sharing stopped: invalid or out-of-scope device request");
                    }
                    if connected.elapsed() >= MAX_BACKOFF {
                        backoff = Duration::from_secs(1);
                    }
                }
                Err(http::Failure::Stop(message)) => bail!("{message}"),
                Err(http::Failure::Conflict)
                    if !previously_connected && self.scope != DeviceScope::Owner =>
                {
                    bail!(
                        "Device slot unavailable. Stop the other share or choose a different --name."
                    );
                }
                // A previous socket may still own the name briefly, even on
                // the first attempt after a service restart or system resume.
                Err(http::Failure::Conflict | http::Failure::Retry) | Ok(_) => {}
            }
            if self.slot.as_ref().is_some_and(|slot| !slot.retry()) {
                return Ok(());
            }
            eprintln!(
                "Device disconnected. Reconnecting in {}s...",
                backoff.as_secs()
            );
            sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }
}

/// A share is revoked on either an account switch or same-account key rotation.
/// Keep only the identity and key digest between connection attempts.
struct Login {
    tenant: String,
    key_hash: [u8; 32],
    saved: bool,
    #[cfg(target_os = "linux")]
    consent: Option<laptop::Consent>,
}

impl Login {
    fn load() -> Result<(Self, SecretString)> {
        ensure!(
            jcode_env::var_os(SERVERLESS_URL_ENV).is_none_or(|url| url == DEFAULT_SERVERLESS_URL)
                && catalog::configured_api_base()
                    .is_none_or(|base| base == catalog::DEFAULT_JCODE_API_BASE)
                && !crate::serverless_client::mobile_execution()
                && jcode_env::var_os("JCODE_EXECUTION_ACCOUNT_SHA256").is_none()
                && !jcode_env::var("JCODE_SERVERLESS_VAULT_READ_ONLY").is_ok_and(|s| s == "1"),
            "Sharing requires a local production Jcode login and https://runtime.jcode.sh"
        );
        let tenant = crate::provider_catalog::load_env_value_from_env_or_config(
            catalog::JCODE_ACCOUNT_ID_ENV,
            catalog::JCODE_ENV_FILE,
        )
        .context(SIGN_IN)?;
        let token = SecretString::new(catalog::configured_api_key().context(SIGN_IN)?);
        ensure!(
            TenantId::remote(&tenant).is_ok()
                && !token.expose().is_empty()
                && token.expose().len() <= 4096
                && token.expose().bytes().all(|b| b.is_ascii_graphic()),
            "{SIGN_IN}"
        );
        // An inherited environment must not mask a later `jcode account logout`
        // or account switch on disk.
        let saved = |key| {
            crate::provider_catalog::load_env_value_from_config_file(key, catalog::JCODE_ENV_FILE)
        };
        let saved_id = saved(catalog::JCODE_ACCOUNT_ID_ENV);
        let saved_key = saved(catalog::JCODE_API_KEY_ENV).map(SecretString::new);
        ensure!(
            saved(catalog::JCODE_API_BASE_ENV)
                .is_none_or(|base| base == catalog::DEFAULT_JCODE_API_BASE)
                && ((saved_id.is_none() && saved_key.is_none())
                    || (saved_id.as_ref() == Some(&tenant) && saved_key.as_ref() == Some(&token))),
            "Conflicting local Jcode logins. {SIGN_IN}"
        );
        let key_hash = Sha256::digest(token.expose().as_bytes()).into();
        Ok((
            Self {
                tenant,
                key_hash,
                saved: saved_id.is_some(),
                #[cfg(target_os = "linux")]
                consent: None,
            },
            token,
        ))
    }

    fn refresh(&self) -> Result<SecretString> {
        let (current, token) = Self::load().map_err(|_| anyhow::anyhow!(SIGN_IN_CHANGED))?;
        ensure!(
            current.tenant == self.tenant
                && current.key_hash == self.key_hash
                && current.saved == self.saved,
            "{SIGN_IN_CHANGED}"
        );
        #[cfg(target_os = "linux")]
        if let Some(consent) = &self.consent {
            consent.check()?;
        }
        Ok(token)
    }

    async fn monitor(&self, awake: Awake) -> Result<()> {
        loop {
            sleep(LOGIN_INTERVAL).await;
            self.refresh()?;
            if awake.resumed() {
                return Ok(());
            }
        }
    }
}

enum Lease<'a> {
    SignedIn {
        login: &'a Login,
        permission: DeviceLease,
        awake: Awake,
    },
    #[cfg(test)]
    Fixture(&'a str),
}

impl Lease<'_> {
    fn owner(&self) -> Result<&str> {
        match self {
            Self::SignedIn {
                login,
                permission,
                awake,
            } => {
                // Never authorize a call from the identity in the frame or wait
                // for the polling interval to notice revocation. Check wall time
                // too, since the async timer may not advance during suspend.
                login.refresh()?;
                ensure!(
                    !awake.resumed() && !permission.remaining().is_zero(),
                    "Device grant expired"
                );
                Ok(&login.tenant)
            }
            #[cfg(test)]
            Self::Fixture(tenant) => Ok(tenant),
        }
    }
}

pub(super) struct Access<'a> {
    device: &'a Device,
    lease: Lease<'a>,
}

impl Access<'_> {
    pub(super) fn recorder(&self, session: &str) -> Option<impl FnOnce(&Frame) + Send + use<>> {
        self.device.receipts.recorder(session)
    }

    pub(super) fn start<F: Future<Output = u64> + Send + 'static>(
        &self,
        id: u64,
        session: &str,
        work: F,
    ) -> Result<(), F> {
        if self.device.scope != DeviceScope::Owner {
            return Err(work);
        }
        self.device.receipts.start(id, session, work)
    }

    pub(super) fn cancel(&self, id: u64) {
        self.device.receipts.cancel(id);
    }

    pub(super) fn revoke(&self) {
        self.device.receipts.clear();
    }

    pub(super) fn set_draining(&self, draining: bool) -> Result<()> {
        self.lease.owner()?;
        let slot = self
            .device
            .slot
            .as_ref()
            .filter(|s| s.negotiated())
            .context("unnegotiated device drain")?;
        slot.notice(draining);
        Ok(())
    }

    pub(super) fn cancel_previous(&self, id: u64, session: &str) {
        self.device.receipts.cancel_previous(id, session);
    }

    pub(super) fn lookup(
        &self,
        id: u64,
        session: String,
    ) -> impl Future<Output = Frame> + Send + use<> {
        self.device.receipts.lookup(id, session)
    }

    pub(super) fn directory(&self) -> PathBuf {
        PathBuf::from(&self.device.workdir)
    }

    pub(super) fn admit(&self, frame: &Frame) -> Result<()> {
        let allowed = match frame {
            // No chat data in an echo. Sampling the machine, unlike an echo,
            // requires the same live grant and exact chat scope as a Call.
            Frame::EnvPing { .. } => {
                self.lease.owner()?;
                true
            }
            Frame::EnvResources { session_id, .. } => self
                .device
                .scope
                .permits_frame(self.lease.owner()?, session_id),
            Frame::ReceiptLookup { id, session_id } | Frame::ReceiptCancel { id, session_id } => {
                *id != 0
                    && self.device.scope == DeviceScope::Owner
                    && self
                        .device
                        .scope
                        .permits_frame(self.lease.owner()?, session_id)
                    && self.device.receipts.enabled()
            }
            // IDs are unique to this socket. Cancellation can only affect an
            // already admitted request from the same share.
            Frame::Cancel { id } => *id != 0,
            Frame::DeviceDrain { .. } => {
                self.device.scope == DeviceScope::Owner
                    && self
                        .device
                        .slot
                        .as_ref()
                        .is_some_and(roll::Slot::negotiated)
            }
            Frame::DeviceRevoke => {
                self.device.scope == DeviceScope::Owner && self.device.receipts.enabled()
            }
            Frame::Call {
                name,
                session_id,
                working_dir: Some(dir),
                ..
            } => {
                ROUTED.contains(&name.as_str())
                    && dir.to_str() == Some(self.device.workdir.as_str())
                    && self
                        .device
                        .scope
                        .permits_frame(self.lease.owner()?, session_id)
            }
            _ => false,
        };
        ensure!(allowed, "out-of-scope device request");
        Ok(())
    }
}

/// Foreground sharing never grants access outside the selected mobile chats.
pub async fn share_mobile_device(
    name: Option<String>,
    workdir: Option<PathBuf>,
    session: Option<String>,
    all_chats: bool,
) -> Result<()> {
    let device = Device::new(name, workdir, session, all_chats)?;
    let (login, _) = Login::load()?;
    share(device, login).await
}

async fn share(device: Device, login: Login) -> Result<()> {
    #[cfg(target_os = "linux")]
    ensure!(
        (device.scope == DeviceScope::Owner) == login.consent.is_some(),
        "Missing or mismatched laptop enrollment"
    );
    let client = http::client()?;
    eprintln!("{}", device.warning());
    // The owner drops the whole worker (including its JoinSet) on logout or
    // Ctrl-C, even during a blocked handshake, idle read or reconnect delay.
    tokio::select! {
        biased;
        stop = tokio::signal::ctrl_c() => {
            stop?;
            eprintln!("Sharing stopped.");
            Ok(())
        }
        result = device.run(&login, async |link, token| http::connect(&client, link, &login, token).await) => result,
    }
}

#[cfg(test)]
pub(crate) struct TestOwner(Device);

#[cfg(test)]
impl TestOwner {
    pub(crate) fn new(dir: PathBuf) -> Result<Self> {
        Ok(Self(Device::scoped(
            Some("laptop".into()),
            Some(dir),
            DeviceScope::Owner,
        )?))
    }

    pub(crate) async fn serve(
        &self,
        stream: tokio::io::DuplexStream,
        tenant: &str,
        socket: uuid::Uuid,
    ) -> Result<()> {
        self.0.receipts.connected(
            socket,
            DeviceLease::new(SystemTime::now() + Duration::from_secs(120), false),
            true,
        );
        self.0
            .serve(stream, Wire::Json, Lease::Fixture(tenant))
            .await
    }
}

#[cfg(test)]
pub(crate) async fn serve_test_share(
    stream: tokio::net::TcpStream,
    tenant: &str,
    scope: &str,
    cwd: &str,
) -> Result<()> {
    TenantId::remote(tenant)?;
    let device = Device::scoped(
        Some("test-device".into()),
        Some(cwd.into()),
        DeviceScope::parse(scope).context("invalid test scope")?,
    )?;
    device
        .serve(stream, Wire::Json, Lease::Fixture(tenant))
        .await
}

#[cfg(test)]
#[path = "share_tests.rs"]
mod tests;
