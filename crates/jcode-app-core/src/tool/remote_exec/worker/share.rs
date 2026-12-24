//! Explicit, foreground-only Cloud device sharing. The gateway verifies the
//! account and grant. Independently constrain every request to the user's CLI
//! selection here, before any of the broader reverse-worker RPCs can run.
use super::{Frame, ROUTED, WorkerLifecycle, serve_worker};
use crate::serverless_client::{DEFAULT_SERVERLESS_URL, SERVERLESS_URL_ENV};
use crate::subscription_catalog as catalog;
use anyhow::{Context, Result, bail, ensure};
use jcode_serverless::gateway::{valid_device_name, valid_mobile_id};
use jcode_serverless::{SecretString, TenantId};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

#[path = "share_http.rs"]
mod http;

const SIGN_IN: &str = "Sign in on this computer with `jcode account login` before sharing.";
const SIGN_IN_CHANGED: &str = "Sharing stopped: your Jcode login changed or was removed.";
const LOGIN_INTERVAL: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

struct Device {
    name: String,
    workdir: String,
    // Only an explicit --all-chats can construct a wildcard.
    scope: String,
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
            (Some(id), false) if valid_mobile_id(&id) => id,
            (None, true) => "*".to_owned(),
            _ => bail!("Specify either --session <session_exec-...> or --all-chats"),
        };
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
        })
    }

    fn warning(&self) -> String {
        let scope = if self.scope == "*" {
            "ALL current and future Cloud chats on your signed-in account"
        } else {
            &self.scope
        };
        format!(
            "WARNING: Sharing {} with {scope} gives full local shell access as your user.\n\
             Starting directory: {:?}. This is NOT a sandbox. Press Ctrl-C to stop sharing.",
            self.name, self.workdir
        )
    }

    async fn serve<S>(&self, stream: S, tenant: &str) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let access = Access {
            device: self,
            tenant,
        };
        let (reader, writer) = tokio::io::split(stream);
        serve_worker(
            reader,
            writer,
            None,
            WorkerLifecycle::default(),
            Some(access),
        )
        .await
    }

    async fn run<S>(
        &self,
        login: &Login,
        mut connect: impl AsyncFnMut(SecretString) -> Result<S, http::Failure>,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let mut previously_connected = false;
        let mut backoff = Duration::from_secs(1);
        loop {
            // Do not reuse a grant, even after a short or unsuccessful upgrade.
            let connection = timeout(Duration::from_secs(30), connect(login.refresh()?)).await;
            match connection {
                Ok(Ok(stream)) => {
                    login.refresh()?;
                    previously_connected = true;
                    eprintln!(
                        "Connected. Select {} with the env tool in Cloud.",
                        self.name
                    );
                    let connected = Instant::now();
                    if let Err(error) = self.serve(stream, &login.tenant).await
                        && !error.is::<std::io::Error>()
                        && !error.is::<tokio::time::error::Elapsed>()
                    {
                        bail!("Sharing stopped: invalid or out-of-scope device request");
                    }
                    if connected.elapsed() >= MAX_BACKOFF {
                        backoff = Duration::from_secs(1);
                    }
                }
                Ok(Err(http::Failure::Stop(message))) => bail!("{message}"),
                Ok(Err(http::Failure::Conflict)) if !previously_connected => {
                    bail!(
                        "Device slot unavailable. Stop the other share or choose a different --name."
                    );
                }
                // A previous socket may still own the name briefly after a drop.
                Ok(Err(http::Failure::Conflict | http::Failure::Retry)) | Err(_) => {}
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
#[derive(PartialEq, Eq)]
struct Login {
    tenant: String,
    key_hash: [u8; 32],
    saved: bool,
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
            (saved_id.is_none() && saved_key.is_none())
                || (saved_id.as_ref() == Some(&tenant) && saved_key.as_ref() == Some(&token)),
            "Conflicting local Jcode logins. {SIGN_IN}"
        );
        let key_hash = Sha256::digest(token.expose().as_bytes()).into();
        Ok((
            Self {
                tenant,
                key_hash,
                saved: saved_id.is_some(),
            },
            token,
        ))
    }

    fn refresh(&self) -> Result<SecretString> {
        match Self::load() {
            Ok((current, token)) if &current == self => Ok(token),
            _ => bail!("{SIGN_IN_CHANGED}"),
        }
    }

    async fn monitor(&self) -> Result<()> {
        loop {
            sleep(LOGIN_INTERVAL).await;
            self.refresh()?;
        }
    }
}

pub(super) struct Access<'a> {
    device: &'a Device,
    tenant: &'a str,
}

impl Access<'_> {
    pub(super) fn admit(&self, frame: &Frame) -> Result<()> {
        let allowed = match frame {
            // IDs are unique to this socket. Cancellation can only affect an
            // already admitted request from the same share.
            Frame::Cancel { id } => *id != 0,
            Frame::Call {
                name,
                session_id,
                working_dir: Some(dir),
                ..
            } => {
                ROUTED.contains(&name.as_str())
                    && dir.to_str() == Some(self.device.workdir.as_str())
                    && session_id
                        .strip_prefix(self.tenant)
                        .and_then(|s| s.strip_prefix("::mobile::"))
                        .is_some_and(|id| {
                            valid_mobile_id(id)
                                && (self.device.scope == "*" || self.device.scope == id)
                        })
            }
            _ => false,
        };
        ensure!(allowed, "out-of-scope device request");
        Ok(())
    }
}

/// `jcode server share` is the only entrypoint. No ambient grant, provider,
/// configured worker or ordinary serverless session can opt a device in.
pub async fn share_mobile_device(
    name: Option<String>,
    workdir: Option<PathBuf>,
    session: Option<String>,
    all_chats: bool,
) -> Result<()> {
    let device = Device::new(name, workdir, session, all_chats)?;
    let (login, _) = Login::load()?;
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
        result = login.monitor() => result,
        result = device.run(&login, |token| http::connect(&client, &device, &login, token)) => result,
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
    let device = Device::new(
        Some("test-device".into()),
        Some(cwd.into()),
        (scope != "*").then(|| scope.to_owned()),
        scope == "*",
    )?;
    device.serve(stream, tenant).await
}

#[cfg(test)]
#[path = "share_tests.rs"]
mod tests;
