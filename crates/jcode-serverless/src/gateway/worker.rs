//! An ordinary attach may add a workspace. A recovery attach can only restore
//! the original, disconnected worker for an exact, still-running native turn.
use super::*;
use cancellation::LiveProgress;
use sha2::{Digest, Sha256};

type Metrics = Arc<StdMutex<GatewayMetrics>>;

/// Nagle affects latency, not whether the stream is usable.
pub(super) fn low_latency(stream: &TcpStream) {
    if stream.set_nodelay(true).is_err() {
        oplog::log("gateway could not enable TCP_NODELAY");
    }
}

/// The pin narrows a verified grant. It is never sufficient to authorize a
/// join. A duplicate or non-canonical extension does not negotiate support.
pub(super) fn inference_pin(caps: Option<&str>) -> Option<[u8; 16]> {
    let mut offers = caps?.split(',').filter_map(|s| {
        s.trim()
            .strip_prefix(CAP_INFERENCE_JOBS_V1)?
            .strip_prefix(':')
    });
    let raw = offers.next()?;
    let Ok(id) = uuid::Uuid::parse_str(raw) else {
        return None;
    };
    (offers.next().is_none() && !id.is_nil() && id.to_string() == raw).then_some(id.into_bytes())
}

pub(super) fn routable(ctx: &TenantContext, session: &str, turn: &str) -> bool {
    continuity::uuid(turn) && ctx.mobile_workspace(session).is_none()
}

#[derive(serde::Serialize)]
pub(super) struct Offer {
    pub provider: String,
    pub workdir: Option<String>,
    pub name: Option<String>,
    pub client: Option<String>,
    pub idle_close: bool,
    #[serde(flatten)]
    pub capabilities: WorkerCapabilities,
}

impl Offer {
    // Only the fingerprint crosses the generation boundary. Never replace the
    // owner's workspace, capabilities or authority with the caller's values.
    fn fingerprint(&self) -> Option<[u8; 32]> {
        // An unencodable offer cannot establish affinity. Never hash a fallback.
        let Ok(bytes) = serde_json::to_vec(self) else {
            return None;
        };
        Some(Sha256::digest(bytes).into())
    }
}

pub(super) struct Binding {
    pub ctx: TenantContext,
    pub session: String,
    pub offer: Offer,
    pub attach: WorkerAttachHandler,
}

impl Binding {
    fn matches(&self, tenant: &str, session: &str) -> bool {
        self.ctx.tenant_id().as_key() == tenant && self.session == session
    }
}

/// Capture affinity at admission, not when the next worker connects. This UUID
/// is only a narrowing check on an already authenticated tenant, not a grant.
pub(super) fn pin(
    ctx: &TenantContext,
    session: &str,
    request: &TurnRequest,
    progress: &LiveProgress,
    metrics: &Metrics,
) {
    let Some(client) = request
        .context
        .as_ref()
        .and_then(|c| c.submitting_client_env.as_deref())
        .and_then(client_env)
    else {
        return;
    };
    let m = metrics.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, binding)) = m
        .worker_links
        .iter()
        .filter(|(_, binding)| {
            binding.matches(ctx.tenant_id().as_key(), session)
                && binding.offer.client.as_ref() == Some(&client)
        })
        .max_by_key(|(id, _)| *id)
    {
        progress.worker.get_or_init(|| Arc::clone(binding));
    }
}

pub(super) async fn upgrade(
    stream: TcpStream,
    binding: Binding,
    turn: Option<&str>,
    metrics: Metrics,
) -> Result<()> {
    let form_v1 = binding.offer.capabilities.form_v1;
    let Some(turn) = turn else {
        return serve(stream, Arc::new(binding), None, form_v1, metrics).await;
    };
    let Some(origin) = binding.offer.fingerprint() else {
        return rejected(stream).await;
    };
    if continuity::uuid(turn) && binding.offer.client.is_some() {
        let ctx = &binding.ctx;
        let session = &binding.session;
        if let Some(active) = live(&metrics, ctx, session, turn) {
            return reconnect(stream, turn, active, origin, form_v1, metrics).await;
        }
        #[cfg(target_os = "linux")]
        if owner::transfer(&stream, ctx, session, turn, owner::Request::Worker(origin)).await {
            return Ok(());
        }
    }
    rejected(stream).await
}

fn live(
    metrics: &Metrics,
    ctx: &TenantContext,
    session: &str,
    turn: &str,
) -> Option<Arc<LiveProgress>> {
    metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancellations
        .live_progress(ctx.tenant_id().as_key(), session, turn)
}

async fn rejected(mut stream: TcpStream) -> Result<()> {
    respond(
        &mut stream,
        "409 Conflict",
        "text/plain",
        b"original worker unavailable",
    )
    .await
}

async fn reconnect(
    stream: TcpStream,
    turn: &str,
    active: Arc<LiveProgress>,
    origin: [u8; 32],
    form_v1: bool,
    metrics: Metrics,
) -> Result<()> {
    let Some(binding) = active
        .worker
        .get()
        .filter(|b| b.offer.fingerprint() == Some(origin))
    else {
        return rejected(stream).await;
    };
    let binding = binding.clone();
    let expected = Arc::downgrade(&active);
    drop(active);
    serve(stream, binding, Some((turn, expected)), form_v1, metrics).await
}

struct Registration(Metrics, u64);

impl Drop for Registration {
    fn drop(&mut self) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        m.worker_links.remove(&self.1);
        m.worker_closed(self.1);
    }
}

fn register(
    metrics: &Metrics,
    binding: &Arc<Binding>,
    recovery: Option<(&str, std::sync::Weak<LiveProgress>)>,
) -> Option<Registration> {
    let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
    let tenant = binding.ctx.tenant_id().as_key();
    let session = &binding.session;
    if let Some((turn, active)) = recovery {
        // Reserve before 101. Racing recoveries must never replace an online
        // device, including an explicit attachment made during the outage.
        let current = m.cancellations.live_progress(tenant, session, turn)?;
        if !active.ptr_eq(&Arc::downgrade(&current))
            || m.worker_links
                .values()
                .any(|other| other.matches(tenant, session))
        {
            return None;
        }
    }
    let id = m.worker_opened(WorkerSnapshot {
        tenant_id: tenant.to_owned(),
        session_id: session.clone(),
        workdir: binding.offer.workdir.clone(),
        connected_at_unix_s: now_unix_s(),
        idle_since_unix_s: None,
    });
    m.worker_links.insert(id, binding.clone());
    Some(Registration(metrics.clone(), id))
}

async fn serve(
    mut stream: TcpStream,
    binding: Arc<Binding>,
    recovery: Option<(&str, std::sync::Weak<LiveProgress>)>,
    form_v1: bool,
    metrics: Metrics,
) -> Result<()> {
    let Some(_connection) = register(&metrics, &binding, recovery) else {
        // EOF on the old socket may still be draining. A bounded retry is
        // safe, unlike accepting a second worker on top of a live one.
        return respond(
            &mut stream,
            "503 Service Unavailable",
            "text/plain",
            b"worker still in use",
        )
        .await;
    };
    let offer = &binding.offer;
    // Only on-demand clients promise not to reconnect automatically on EOF.
    let idle = offer
        .idle_close
        .then(|| {
            metrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .idle
                .track(binding.ctx.tenant_id().as_key(), &binding.session, false)
        })
        .flatten();
    let shutdown = if idle.is_some() {
        let socket = stream.into_std()?;
        let control = socket.try_clone()?;
        stream = TcpStream::from_std(socket)?;
        Some(control)
    } else {
        None
    };
    // Don't hold a tiny call or cancel behind the 101 or a previous RPC.
    if form_v1 {
        low_latency(&stream);
    }
    let switch_resp = WorkerCapabilities::upgrade_response(WORKER_UPGRADE_PROTOCOL, form_v1);
    stream.write_all(switch_resp.as_bytes()).await?;
    stream.flush().await?;
    let attached = (binding.attach)(
        binding.ctx.clone(),
        binding.session.clone(),
        stream,
        offer.workdir.clone(),
        offer.name.clone(),
        offer.client.clone(),
        WorkerCapabilities {
            form_v1,
            ..offer.capabilities
        },
    );
    tokio::pin!(attached);
    if let (Some(idle), Some(socket)) = (idle, shutdown) {
        tokio::select! {
            () = &mut attached => {},
            result = idle.close_when_idle(socket) => {
                if let Err(error) = result { oplog::log(format!("gateway idle shutdown: {error}")); }
                attached.await;
            }
        }
    } else {
        attached.await;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) mod owner;

#[cfg(test)]
mod tests;
