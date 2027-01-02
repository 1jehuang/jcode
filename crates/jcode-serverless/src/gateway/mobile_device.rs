//! An explicitly shared computer is *not* a native session worker. Neither
//! the session worker upgrade nor a tenant grant on its own
//! may publish a device. No worker-supplied string ever selects a tenant.
use super::*;

mod lease;
mod scope;
pub use lease::{DeviceCheck, DeviceLease};
pub use scope::DeviceScope;

#[cfg(test)]
mod tests;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

pub const MOBILE_DEVICE_PATH: &str = "/v1/mobile/device";
pub const MOBILE_DEVICE_PROTOCOL: &str = "jcode-mobile-device-v1";
pub const MOBILE_SHARE_HEADER: &str = "x-jcode-share";

pub fn valid_device_name(name: &str) -> bool {
    jcode_provider_core::ExecutionEnvironmentKind::Device.valid_name(name)
}

pub fn valid_mobile_id(id: &str) -> bool {
    scope::valid_mobile_id(id)
}

pub type MobileDeviceHandler = Arc<
    dyn Fn(MobileDevice, TcpStream) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + Sync,
>;

// An owner may carry a Bash receipt through one reconnect. The
// gateway chooses a fresh, opaque socket identity after authentication. This
// is neither a worker registration credential nor authority to route calls.
struct ReceiptLink {
    socket: Uuid,
    previous: Option<Uuid>,
    jobs: bool,
    drain_notices: bool,
}

/// Issued only after a matching account bearer and signed worker grant.
/// Not serializable, and never contains either credential.
pub struct MobileDevice {
    owner: TenantId,
    scope: DeviceScope,
    name: String,
    directory: PathBuf,
    status: bool,
    form_v1: bool,
    receipts: Option<ReceiptLink>,
    lease: DeviceLease,
    draining: Arc<AtomicBool>,
}

impl MobileDevice {
    pub const RECEIPT_HEADER: &'static str = "x-jcode-owner-receipts";
    pub const JOB_HEADER: &'static str = "x-jcode-owner-jobs";
    pub const DRAIN_HEADER: &'static str = "x-jcode-owner-drain";
    pub const RECONNECT: Duration = Duration::from_secs(10);

    pub fn supports_receipts(&self) -> bool {
        self.is_owner_device() && self.receipts.is_some()
    }

    /// Both the issuing and retrieving connections must offer this behavior.
    pub fn supports_running_receipts(&self) -> bool {
        self.is_owner_device() && self.receipts.as_ref().is_some_and(|link| link.jobs)
    }

    /// Lifecycle only. A notice never names a destination or transfers a grant.
    pub fn supports_drain_notices(&self) -> bool {
        self.is_owner_device()
            && self
                .receipts
                .as_ref()
                .is_some_and(|link| link.drain_notices)
    }

    /// The caller also checks the original turn and both live grants. Never
    /// identify a returning laptop by account, name or path alone.
    pub fn returns_receipts_for(&self, original: &Self) -> bool {
        self.supports_receipts()
            && original.supports_receipts()
            && self.owner == original.owner
            && self.name == original.name
            && self.directory.as_os_str() == original.directory.as_os_str()
            && self.receipts.as_ref().and_then(|r| r.previous)
                == original.receipts.as_ref().map(|r| r.socket)
    }

    pub fn owner(&self) -> &TenantId {
        &self.owner
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn is_owner_device(&self) -> bool {
        matches!(self.scope, DeviceScope::Owner)
    }
    pub fn directory(&self) -> &std::path::Path {
        &self.directory
    }
    pub fn supports_status(&self) -> bool {
        self.status
    }
    pub fn uses_form_v1(&self) -> bool {
        self.form_v1
    }
    pub fn remaining(&self) -> Duration {
        self.lease.remaining()
    }
    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    /// Report only presence, with exactly the scope verified at the upgrade.
    pub fn presence(&self, alive: &Arc<AtomicBool>) -> impl Drop + use<> {
        let chat = match &self.scope {
            DeviceScope::Chat(id) => id.as_str(),
            DeviceScope::AllMobile | DeviceScope::Owner => "*",
        };
        EnvironmentActivity::connected(
            &self.owner.session_key(&format!("mobile::{chat}")),
            ExecutionTarget::Device(self.name.clone()),
            alive,
        )
    }

    pub fn permits(&self, workspace: &MobileWorkspace) -> bool {
        workspace.device_authority().permits_device(
            self.scope.permits_turn(
                self.owner.as_key(),
                workspace.tenant().as_key(),
                workspace.session_id(),
                workspace.mobile_id().is_some(),
            ),
            !self.remaining().is_zero(),
            now_unix_s(),
        )
    }

    /// Derive this from the verified turn, never an env argument, device
    /// announcement or tool input. A native RPC copied to an owner socket
    /// without going through this admission is not a valid owner frame.
    pub fn frame_session(&self, workspace: &MobileWorkspace) -> Option<String> {
        if !self.permits(workspace) {
            return None;
        }
        let id = workspace.session_id();
        let suffix = if workspace.is_mobile() {
            format!("mobile::{id}")
        } else {
            id.to_owned()
        };
        let scoped = self.owner.session_key(&suffix);
        if scoped != workspace.session() {
            return None;
        }
        let frame = if self.is_owner_device() {
            self.owner.session_key(&format!("owner::{suffix}"))
        } else {
            scoped
        };
        self.scope
            .permits_frame(self.owner.as_key(), &frame)
            .then_some(frame)
    }

    /// The runtime reserves the name and enforces its account cap before 101.
    pub async fn accept(&self, stream: &mut TcpStream) -> Result<()> {
        anyhow::ensure!(
            !self.remaining().is_zero() && !self.draining(),
            "device registration expired"
        );
        if self.form_v1 {
            worker::low_latency(stream);
        }
        let mut headers =
            WorkerCapabilities::upgrade_response(MOBILE_DEVICE_PROTOCOL, self.form_v1);
        if self.lease.renewable() {
            headers.insert_str(
                headers.len() - 2,
                &format!("{}: {}\r\n", DeviceLease::HEADER, DeviceLease::VERSION),
            );
        }
        if let Some(link) = &self.receipts {
            headers.insert_str(
                headers.len() - 2,
                &format!("{}: {}\r\n", Self::RECEIPT_HEADER, link.socket),
            );
            if link.jobs {
                headers.insert_str(headers.len() - 2, &format!("{}: v1\r\n", Self::JOB_HEADER));
            }
            if link.drain_notices {
                headers.insert_str(
                    headers.len() - 2,
                    &format!("{}: v1\r\n", Self::DRAIN_HEADER),
                );
            }
        }
        tokio::time::timeout(REQUEST_READ_TIMEOUT, stream.write_all(headers.as_bytes())).await??;
        Ok(())
    }

    pub async fn reject(stream: &mut TcpStream) -> Result<()> {
        respond(
            stream,
            "409 Conflict",
            "text/plain",
            b"device slot unavailable",
        )
        .await
    }
}

#[derive(Default)]
pub(super) struct Headers {
    grant_seen: bool,
    upgrade: bool,
    connection: bool,
    share: Option<DeviceScope>,
    name: Option<String>,
    directory: Option<PathBuf>,
    status: Option<bool>,
    form_v1: bool,
    receipts: bool,
    jobs: bool,
    drain_notices: bool,
    renewable: bool,
    previous: Option<Uuid>,
}

impl Headers {
    /// Reject duplicate or ambiguous scope information before any upgrade.
    /// In particular, missing or malformed chat IDs never mean all chats.
    pub(super) fn record(&mut self, key: &str, val: &str) -> bool {
        match key {
            GRANT_HEADER => !std::mem::replace(&mut self.grant_seen, true),
            DeviceLease::HEADER => {
                val == DeviceLease::VERSION && !std::mem::replace(&mut self.renewable, true)
            }
            MobileDevice::JOB_HEADER => val == "v1" && !std::mem::replace(&mut self.jobs, true),
            MobileDevice::DRAIN_HEADER => {
                val == "v1" && !std::mem::replace(&mut self.drain_notices, true)
            }
            MobileDevice::RECEIPT_HEADER => {
                if std::mem::replace(&mut self.receipts, true) {
                    return false;
                }
                if val == "v1" {
                    return true;
                }
                self.previous = val.strip_prefix("v1:").and_then(|s| {
                    let Ok(id) = Uuid::parse_str(s) else {
                        return None;
                    };
                    (id.get_version_num() == 4 && id.to_string() == s).then_some(id)
                });
                self.previous.is_some()
            }
            CAPABILITIES_HEADER => {
                let offers = |name| val.split(',').any(|c| c.trim() == name);
                self.form_v1 = offers(CAP_WORKER_WIRE_V1);
                self.status.replace(offers(CAP_ENV_STATUS_V1)).is_none()
            }
            "upgrade" => {
                val == MOBILE_DEVICE_PROTOCOL && !std::mem::replace(&mut self.upgrade, true)
            }
            "connection" => {
                val.eq_ignore_ascii_case("upgrade")
                    && !std::mem::replace(&mut self.connection, true)
            }
            MOBILE_SHARE_HEADER => {
                DeviceScope::parse(val).is_some_and(|scope| self.share.replace(scope).is_none())
            }
            ENV_NAME_HEADER => {
                valid_device_name(val) && self.name.replace(val.to_owned()).is_none()
            }
            // An opaque working directory on the *laptop*. Never resolve it on the host.
            WORKDIR_HEADER => {
                !val.is_empty()
                    && val.len() <= 4096
                    && !val.chars().any(char::is_control)
                    && self.directory.replace(PathBuf::from(val)).is_none()
            }
            "content-length" => val == "0",
            "transfer-encoding" => false,
            _ => true,
        }
    }

    pub(super) async fn upgrade(
        self,
        mut stream: TcpStream,
        tenant: TenantId,
        account: Option<SecretString>,
        expires: u64,
        handlers: GatewayHandlers,
        metrics: Arc<StdMutex<GatewayMetrics>>,
    ) -> Result<()> {
        let (Some(attach), Some(verify)) = (handlers.mobile_device, handlers.account_verifier)
        else {
            return respond(
                &mut stream,
                "501 Not Implemented",
                "text/plain",
                b"sharing unavailable",
            )
            .await;
        };
        let (true, true, Some(scope), Some(name), Some(directory)) = (
            self.upgrade,
            self.connection,
            self.share,
            self.name,
            self.directory,
        ) else {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid device upgrade",
            )
            .await;
        };
        if (self.receipts && scope != DeviceScope::Owner)
            || ((self.jobs || self.drain_notices) && !self.receipts)
        {
            return respond(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                b"invalid device upgrade",
            )
            .await;
        }
        let Some(account) = account else {
            return respond(
                &mut stream,
                "401 Unauthorized",
                "text/plain",
                b"account required",
            )
            .await;
        };
        let draining = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .draining
            .clone();
        if draining.load(Ordering::Acquire) {
            return respond(
                &mut stream,
                "503 Service Unavailable",
                "text/plain",
                b"reconnect",
            )
            .await;
        }
        let verified =
            tokio::time::timeout(REQUEST_READ_TIMEOUT, verify(account.expose().to_owned())).await;
        let until = UNIX_EPOCH
            .checked_add(Duration::from_secs(expires))
            .unwrap_or(UNIX_EPOCH);
        let lease = DeviceLease::new(until, self.renewable);
        let identity = match verified {
            Ok(Ok(tenant)) => Some(tenant),
            Ok(Err(_)) | Err(_) => None,
        };
        if !workspace_access::authenticated(
            tenant.as_key(),
            identity.as_ref().map(TenantId::as_key),
        ) || lease.remaining().is_zero()
        {
            return respond(
                &mut stream,
                "403 Forbidden",
                "text/plain",
                b"device authorization failed",
            )
            .await;
        }
        let device = MobileDevice {
            owner: tenant.clone(),
            scope,
            name,
            directory,
            status: self.status.unwrap_or(false),
            form_v1: self.form_v1,
            receipts: self.receipts.then(|| ReceiptLink {
                socket: Uuid::new_v4(),
                previous: self.previous,
                jobs: self.jobs,
                drain_notices: self.drain_notices,
            }),
            draining,
            lease: lease.clone(),
        };
        // No bearer in MobileDevice, the RPC dispatcher, or any detached task.
        // The original authenticated request alone owns both futures. This
        // also works while a gateway drains and new HTTP traffic goes elsewhere.
        let credential = self.renewable.then_some(account);
        let maintain = lease.maintain(|| async {
            let Some(token) = &credential else {
                return DeviceCheck::Denied;
            };
            match verify(token.expose().to_owned()).await {
                Ok(checked) if checked == tenant => DeviceCheck::Confirmed(
                    SystemTime::now() + Duration::from_secs(workspace_access::GRANT_TTL_SECS),
                ),
                Err(e) if e.is::<AccountCheckUnavailable>() => DeviceCheck::Unavailable,
                _ => DeviceCheck::Denied,
            }
        });
        tokio::select! {
            biased;
            _ = maintain => Ok(()),
            result = attach(device, stream) => result,
        }
    }
}
