//! Gateway handlers, listener lifecycle, and startup recovery policy.

use super::*;

/// Acquire executor resources after session admission but before charging usage.
/// The returned guard stays alive until execution completes or is cancelled.
pub type TurnAdmission = Arc<
    dyn Fn(
            TenantContext,
            String,
        ) -> Pin<Box<dyn Future<Output = Result<Arc<dyn Send + Sync>>> + Send>>
        + Send
        + Sync,
>;

pub type TurnExecutor = Arc<
    dyn Fn(
            TenantContext,
            String,
            TurnRequest,
        ) -> Pin<Box<dyn Future<Output = Result<TurnResult>> + Send>>
        + Send
        + Sync,
>;

/// Features offered on this specific upgraded connection. A turn's header,
/// a version number or a previous binding is not sufficient.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct WorkerCapabilities {
    /// The device's per-attachment nonce participates in the recovery fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_pin: Option<[u8; 16]>,
    /// Only the original authenticated Binding owns this generation. A new
    /// ordinary attach, even with an identical offer, gets a different link.
    #[serde(skip)]
    pub inference_link: Option<uuid::Uuid>,
    pub probe: bool,
    // Preserve the recovery fingerprint for older workers across a roll.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bash_terminal: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub status: bool,
    // Framing is negotiated anew on each socket, not an affinity or authority
    // claim. Preserve the worker fingerprint across mixed-version deployments.
    #[serde(skip)]
    pub form_v1: bool,
}

impl WorkerCapabilities {
    pub const WIRE_HEADER: &'static str = "X-Jcode-Worker-Wire";
    pub const FORM_V1: &'static str = "form.v1";

    pub(super) fn upgrade_response(protocol: &str, form_v1: bool) -> String {
        let mut headers = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {protocol}\r\nConnection: Upgrade\r\n"
        );
        if form_v1 {
            headers.push_str(&format!("{}: {}\r\n", Self::WIRE_HEADER, Self::FORM_V1));
        }
        headers.push_str("\r\n");
        headers
    }
}

pub type WorkerAttachHandler = Arc<
    dyn Fn(
            TenantContext,
            String,
            TcpStream,
            Option<String>,
            Option<String>,
            Option<String>,
            WorkerCapabilities,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

pub type AccountVerifier =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<TenantId>> + Send>> + Send + Sync>;

/// Discover provider-default models only for the slots a tenant's vault holds.
pub type MobileModelDiscoverer = fn(&[String]) -> Vec<jcode_harness_api::ModelRouteInfo>;

#[derive(Clone, Default)]
pub struct GatewayHandlers {
    /// Discover provider-default models only for slots reported by this tenant's vault.
    pub mobile_models: Option<MobileModelDiscoverer>,
    /// Preview the unpinned route without fetching a credential or starting a turn.
    pub mobile_oauth: Option<MobileOAuth>,
    pub turn_admission: Option<TurnAdmission>,
    pub turn_executor: Option<TurnExecutor>,
    pub worker_attach: Option<WorkerAttachHandler>,
    /// Deliberate laptop shares, never regular session workers.
    pub mobile_device: Option<MobileDeviceHandler>,
    /// Verifies a Jcode account token for grant exchange and live sandbox access.
    pub account_verifier: Option<AccountVerifier>,
    /// Test fixtures never contact the production relay or provider vault.
    #[cfg(test)]
    pub(super) inbox_check: Option<fn(&str, &str) -> Result<bool>>,
    /// Triggered by authenticated `POST /v1/admin/reload` (e.g. from a GitHub Release webhook).
    pub reload_handler: Option<ReloadHandler>,
    /// When set, `GET /v1/admin/status` and `POST /v1/admin/reload` require `X-Jcode-Admin-Token` matching this secret.
    pub admin_token: Option<SecretString>,
    /// Optional override for per-tenant turns/minute rate limit (defaults to 60).
    pub max_turns_per_minute: Option<usize>,
}

fn operator_setting(name: &str) -> Result<Option<String>> {
    match jcode_env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("{name} must be Unicode"),
    }
}

fn recovery_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        )
    })
}

#[test]
fn rolling_recovery_requires_explicit_operator_opt_out() {
    for value in [None, Some(""), Some("1"), Some("true"), Some("typo")] {
        assert!(recovery_enabled(value));
    }
    for value in [Some("0"), Some("false"), Some(" off "), Some("FALSE")] {
        assert!(!recovery_enabled(value));
    }
}

pub struct ServerlessGateway {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ServerlessGateway {
    pub async fn start(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
    ) -> Result<Self> {
        Self::start_with_handlers(
            bind_addr,
            storage_root,
            proxy_endpoint,
            signer,
            GatewayHandlers::default(),
        )
        .await
    }

    pub async fn start_with_handlers(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
        mut handlers: GatewayHandlers,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        // A rolling replacement can share tenant storage while the previous
        // generation still owns live turns. Recovery must then be explicitly
        // disabled to avoid replaying those turns and their tool side effects.
        // Only the operator's process environment controls this startup policy.
        let recover = operator_setting("JCODE_SERVERLESS_RECOVER_INFLIGHT")?;
        let recovered = if recovery_enabled(recover.as_deref()) {
            scan_inflight_checkpoints(&storage_root)
        } else {
            Vec::new()
        };
        let mut initial_metrics = GatewayMetrics::new(proxy_endpoint.clone(), storage_root.clone());
        #[cfg(target_os = "linux")]
        if !recovery_enabled(recover.as_deref()) && addr.ip() == std::net::Ipv4Addr::LOCALHOST {
            initial_metrics.phone_peers = continuity::phone::Peers::configured(
                operator_setting("JCODE_SERVERLESS_PHONE_PEERS")?.as_deref(),
                addr.port(),
            )?;
        }
        let idle = idle::Policy::parse(operator_setting("JCODE_SERVERLESS_IDLE_CLOSE_SECS")?)?;
        if !cfg!(test) {
            initial_metrics.session_usage.start_release_refresh();
        }
        if handlers.mobile_device.is_some() && handlers.turn_executor.is_some() {
            initial_metrics.device_verifier = handlers.account_verifier.clone();
        }
        handlers.turn_executor = handlers.turn_executor.take().map(|executor| {
            TenantContext::with_turn_grants(initial_metrics.hardware.wrap(executor), signer.clone())
        });
        initial_metrics.idle = idle.clone();
        let metrics = Arc::new(StdMutex::new(initial_metrics));

        if let Some(runtime) = continuity::inbox::Runtime::new(
            &storage_root,
            &proxy_endpoint,
            &signer,
            &handlers,
            &metrics,
        ) {
            runtime.recover();
        }

        // Only unclaimed queue records can be recovered. An interrupted agent
        // may already have sent a tool request before reporting any progress.
        if !recovered.is_empty()
            && let Some(executor) = handlers.turn_executor.clone()
        {
            let storage_root_bg = storage_root.clone();
            let proxy_endpoint_bg = proxy_endpoint.clone();
            let signer_bg = signer.clone();
            let recovery_metrics = metrics.clone();
            let admission = handlers.turn_admission.clone();
            tokio::spawn(async move {
                for cp in recovered {
                    // Never bootstrap a proxy grant from a request field. The
                    // saved proof is checked again under the session lease.
                    let Some(grant_provider) = cp.grant_provider.as_deref() else {
                        continue;
                    };
                    let tid = match TenantId::remote(&cp.tenant_id) {
                        Ok(tid) => tid,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint tenant invalid: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let ctx = match TenantContext::hosted(
                        tid,
                        &storage_root_bg,
                        proxy_endpoint_bg.clone(),
                        &signer_bg,
                        grant_provider,
                        FIXED_PROXY_GRANT_TTL_SECS,
                    ) {
                        Ok(ctx) => ctx,
                        Err(error) => {
                            crate::gateway::oplog::log(format!(
                                "gateway checkpoint store unavailable: {error:#}"
                            ));
                            continue;
                        }
                    };
                    let _turn = idle.track(ctx.tenant_id().as_key(), &cp.session_id, true);
                    if let Err(error) = turns::resume_checkpoint(
                        ctx,
                        cp,
                        &executor,
                        admission.as_ref(),
                        &recovery_metrics,
                    )
                    .await
                    {
                        crate::gateway::oplog::log(format!(
                            "gateway checkpoint recovery failed: {error:#}"
                        ));
                    }
                }
            });
        }
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let storage_root = storage_root.clone();
                let proxy_endpoint = proxy_endpoint.clone();
                let signer = signer.clone();
                let handlers = handlers.clone();
                let metrics = Arc::clone(&metrics);
                tokio::spawn(async move {
                    if let Err(error) = handle_request(
                        stream,
                        storage_root,
                        proxy_endpoint,
                        signer,
                        handlers,
                        metrics,
                    )
                    .await
                    {
                        crate::gateway::oplog::log(format!("gateway request failed: {error:#}"));
                    }
                });
            }
        });
        Ok(Self { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ServerlessGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}
