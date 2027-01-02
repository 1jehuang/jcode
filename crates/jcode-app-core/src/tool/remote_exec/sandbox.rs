//! A managed sandbox is always a private slot. A live verified turn may
//! separately select a share. Neither publishes a generic or callback worker.
use super::*;
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(crate) const NO_ENV: &str = "No execution environment is attached. The tool was not run. Use env action=list to check for a requested computer. For an isolated workspace, use action=sandbox and verify the result before issuing the unrun call. Ordinary chat needs no sandbox.";
pub(crate) const DEVICE_RECOVERY: &str = "If the user requested this device or the work needs its files, changes or credentials, do not switch. Use env action=wait with the device name or explain what needs reconnecting. Only for self-contained work needing a workspace, call env action=sandbox separately and verify the active workspace first. Device files are not copied.";
pub(crate) const SANDBOX_RECOVERY: &str = "Use env action=sandbox separately to reconnect. Verify the active workspace and its state first. Do not switch to a device automatically.";
pub(crate) const NAME: &str = "sandbox";
// Never allow a reverse worker to claim this slot. ':' cannot occur in a
// sanitized device name. Only a privately probed broker stream can fill it.
pub(super) const SLOT: &str = ":sandbox";

pub(super) fn display_name(name: &str) -> &str {
    if name == SLOT { NAME } else { name }
}

/// Direct phone turns always stay on the private Cloud dispatch path, even
/// when explicitly selecting a laptop. Native sessions can select this slot.
pub(crate) fn selected(session: &str) -> bool {
    managed(session)
        || SESSION_ENVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|entry| entry.active_slot() == Some(SLOT))
}

/// `selected()` describes the private dispatch path on phones, not whether
/// the user has actually selected a device. Never silently clear either a
/// live selection or a disconnected slot on a continuation.
pub(crate) fn mobile_checkpoint_ready(session: &str) -> bool {
    managed(session)
        && SESSION_ENVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|entry| {
                entry.active.is_none()
                    && entry.shared.is_none()
                    && entry
                        .sandbox_turn
                        .upgrade()
                        .and_then(|p| p.workspace.clone())
                        .is_some_and(|w| {
                            w.mobile_id().is_some()
                                && w.session() == session
                                && w.device_authorized()
                        })
            })
}

/// Only the live authenticated turn owns this permit. Retaining a session
/// selection across reconnects does not grant a legacy caller access to it.
#[must_use]
pub(crate) struct Turn {
    session: String,
    permit: Arc<Permit>,
}

pub(super) struct Permit {
    env_allowed: bool,
    // Retention only, never authority or a device selection. A turn can
    // outlive a socket and see a replacement from this same gateway.
    pub(super) roll_pool: std::sync::Weak<mobile_device::Pool>,
    // Only weak references to the request credentials. The pointer identity,
    // not the public session ID, distinguishes two turns of the same chat.
    pub(super) workspace: Option<jcode_serverless::gateway::MobileWorkspace>,
}

impl Permit {
    pub(super) fn allows_device(
        &self,
        workspace: &jcode_serverless::gateway::MobileWorkspace,
    ) -> bool {
        workspace.permits_selection(self.workspace.as_ref(), self.env_allowed)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // Chat-only turns need an entry while running to reject cold workspace
        // calls immediately. Don't accumulate one record per idle conversation.
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = envs.get_mut(&self.session)
            && entry.sandbox_turn.ptr_eq(&Arc::downgrade(&self.permit))
        {
            entry.sandbox_turn = Default::default();
            entry.shared = None;
            if managed(&self.session) {
                entry.active = None;
            }
            if entry.envs.is_empty() && entry.active.is_none() {
                envs.remove(&self.session);
            }
        }
    }
}

pub(crate) fn enter(session: &str, selected: bool, authorized: bool, env_allowed: bool) -> Turn {
    install(
        session,
        selected,
        authorized,
        Permit {
            env_allowed,
            roll_pool: Default::default(),
            workspace: None,
        },
    )
}

pub(crate) fn enter_workspace(
    workspace: &jcode_serverless::gateway::MobileWorkspace,
    devices: &Arc<mobile_device::Pool>,
    selected: bool,
    env_allowed: bool,
) -> Turn {
    install(
        workspace.session(),
        selected,
        true,
        Permit {
            env_allowed,
            roll_pool: Arc::downgrade(devices),
            workspace: Some(workspace.clone()),
        },
    )
}

fn install(session: &str, selected: bool, authorized: bool, mut permit: Permit) -> Turn {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    // Serialize the cutoff and publication with the drain-side permit check.
    if !permit.env_allowed || !jcode_serverless::gateway::handoff::before_drain() {
        permit.roll_pool = Default::default();
    }
    let permit = Arc::new(permit);
    let entry = envs.entry(session.to_owned()).or_default();
    entry.sandbox_turn = if authorized {
        Arc::downgrade(&permit)
    } else {
        Default::default()
    };
    // Never inherit an owner selection, including on a native reconnect or
    // overlapping teardown of the previous turn.
    entry.shared = None;
    if managed(session) {
        // A warm channel is reusable but not a selection on a new phone turn.
        entry.active = None;
    } else if selected {
        entry.active = Some(SLOT.into());
    } else if entry.active.as_deref() == Some(SLOT) {
        entry.active = None;
    }
    drop(envs);
    if authorized && dispatch::native(session) {
        let scope = session.to_owned();
        let owner = Arc::downgrade(&permit);
        jcode_serverless::gateway::LiveTurnProgress::on_delivery_loss(move || {
            recheck_after_detach(&scope, &owner);
        });
    }
    Turn {
        session: session.to_owned(),
        permit,
    }
}

/// Losing the viewer does not mean the worker disconnected. Only discard
/// the freshness cache, so the next use verifies the original connection.
fn recheck_after_detach(session: &str, owner: &std::sync::Weak<Permit>) {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = envs.get(session)
        && entry.sandbox_turn.ptr_eq(owner)
    {
        for client in entry.envs.values().filter_map(|slot| slot.client.as_ref()) {
            client.invalidate_probe();
        }
    }
}

pub(crate) fn select(session: &str) {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.entry(session.to_owned()).or_default();
    entry.shared = None;
    entry.active = (!managed(session) || entry.envs.contains_key(SLOT)).then(|| SLOT.into());
    ENV_CHANGED.notify_waiters();
}

/// Disconnect this channel only. Do not stop an account's guest, interrupt a
/// running tool, or silently send the next command to an attached laptop.
pub(crate) fn release(session: &str) -> Result<bool> {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = envs.get_mut(session) else {
        return Ok(false);
    };
    let Some(client) = entry.envs.get(SLOT).and_then(|slot| slot.client.as_ref()) else {
        return Ok(false);
    };
    client.release_if_idle()?;
    remove_slot(&mut envs, session);
    Ok(true)
}

fn remove_slot(envs: &mut HashMap<String, SessionEnvs>, session: &str) {
    if let Some(entry) = envs.get_mut(session) {
        entry.envs.remove(SLOT);
        if managed(session) {
            entry.active = None;
            if entry.sandbox_turn.upgrade().is_none() {
                envs.remove(session);
            }
        }
    }
    ENV_CHANGED.notify_waiters();
}

pub(crate) fn managed(session: &str) -> bool {
    session
        .split_once("::")
        .is_some_and(|(_, id)| id.starts_with("mobile::"))
}

/// Guidance is scoped to this turn's effective tool surface, not a persisted
/// selection, another request's grant, or the capabilities of the laptop.
pub(crate) fn native_recovery(session: &str) -> bool {
    dispatch::native(session)
        && SESSION_ENVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .and_then(|entry| entry.sandbox_turn.upgrade())
            .is_some_and(|permit| permit.env_allowed)
}

/// An explicit list can check a stale active reverse link. Never provision,
/// switch, or refresh the idle grace period of a sandbox in response to it.
pub(crate) async fn refresh_device(session: &str) {
    if dispatch::native(session)
        && let Ok((client, _)) = dispatch::native_client(session)
        && client.guest.get().is_none()
    {
        // The probe updates transport liveness. The list reads that state
        // separately so it can also show offline or replaced devices.
        client.reachable().await;
    }
}

/// Only use before a workspace Call is accepted into a connection's queue.
pub(super) fn not_run(session: &str, entry: Option<&SessionEnvs>) -> anyhow::Error {
    let active = entry.and_then(|e| e.active.as_deref());
    let permit = entry.and_then(|e| e.sandbox_turn.upgrade());
    if active == Some(SLOT) && permit.is_none() {
        return anyhow::anyhow!(
            "Sandbox access needs a fresh authenticated turn. The tool was not run. No device was selected automatically."
        );
    }
    let reason = match active {
        Some(SLOT) => "Environment lost: the selected sandbox is unavailable.",
        None if !worker_required(session) => "No execution environment is attached.",
        _ => "Environment lost: the selected device is offline or its connection changed.",
    };
    let hint = match (permit.is_some_and(|p| p.env_allowed), active) {
        (true, Some(SLOT)) => SANDBOX_RECOVERY,
        (true, _)
            if entry
                .and_then(|e| e.shared.as_ref())
                .is_some_and(mobile_device::Selection::lost_owner) =>
        {
            "For work on that computer, use env action=list now. If needed, use env action=wait for its exact name. Once listed as owner-enrolled, use env action=switch separately and verify the checkout. No new user message is needed for a reconnect. Only for portable work, call env action=sandbox next. Device files are not copied."
        }
        (true, _) => DEVICE_RECOVERY,
        (false, _) => {
            "Wait for the original environment to reconnect. Do not substitute another workspace."
        }
    };
    anyhow::anyhow!("{reason} The tool was not run. {hint}")
}

/// The portable guest serves exactly ROUTED. Keep only tenant-scoped or
/// immutable runtime tools alongside them. A newly installed host tool must
/// not become callable via aliases or a nested batch.
pub(crate) fn allowed(name: &str) -> bool {
    ROUTED.contains(&name)
        || matches!(
            name,
            "env" | "todo" | "bg" | "swarm" | "batch" | "clock" | "jcode_docs"
        )
        // fold_expand reads the runtime's fold ledger, which is scoped to
        // the calling session (see folding::expand_ref_for_session), so a
        // Cloud chat tenant can only ever recover its own folded output.
        || name == "fold_expand"
}

/// Runtime answer to "could this session call this builtin at all": true
/// unless the Cloud-chat sandbox surface would reject it.
pub(crate) fn allowed_for_session(session: &str, name: &str) -> bool {
    !managed(session) || allowed(name)
}

pub(crate) fn check(session: &str, name: &str) -> Result<()> {
    if managed(session) && !allowed(name) {
        // Never retain a host tool named `speak` in the base registry. The
        // gateway installs its own sink after filtering, for this turn only.
        if name == "speak"
            && SESSION_ENVS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(session)
                .and_then(|entry| entry.sandbox_turn.upgrade())
                .is_some_and(|p| p.workspace.as_ref().is_some_and(|w| w.spoken_replies()))
        {
            return Ok(());
        }
        anyhow::bail!(
            "Tool '{name}' is unavailable in Cloud chat. For shell or file operations use env action=sandbox and a supported workspace tool."
        );
    }
    if !ROUTED.contains(&name) || !policy::scoped(session) {
        return Ok(());
    }
    if mobile_device::routed(session) {
        mobile_device::current(session)?;
        return Ok(());
    }
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = envs.get(session) {
        let authorized = entry.sandbox_turn.upgrade().is_some();
        // A stale registration is not a reason to spend the automatic
        // reconnect timeout. Never substitute a different device or guest.
        if (entry.active.as_deref() == Some(SLOT) && !authorized)
            || ((authorized || entry.active.is_some())
                && !entry
                    .active
                    .as_ref()
                    .and_then(|n| entry.envs.get(n))
                    .is_some_and(EnvSlot::online))
        {
            return Err(not_run(session, Some(entry)));
        }
    }
    Ok(())
}

pub(super) fn client(session: &str) -> Option<(Arc<Client>, Option<PathBuf>)> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.get(session)?;
    if !managed(session) && entry.sandbox_turn.upgrade().is_none() {
        return None;
    }
    let slot = entry.envs.get(SLOT)?;
    if !slot.online() {
        return None;
    }
    Some((slot.client.clone()?, slot.config.working_dir.clone()))
}

pub(crate) fn record_visit(session: &str) {
    if let Some((client, _)) = client(session) {
        client.observe(session, false);
    }
}

/// Only explicit starts refresh the grace period. Merely listing environments
/// or observing execution status must never keep an unused guest alive.
pub(crate) fn reuse(session: &str) -> bool {
    client(session).is_some_and(|(client, _)| client.touch())
}

/// Socket-local provenance. Only the opaque ledger ID may be published.
pub(crate) struct Guest {
    pub id: [u8; 32],
    pub github: Option<jcode_serverless::gateway::GitHubGuest>,
}

/// Probe privately before publishing the stream. The startup exchange is the
/// only RPC on the socket until we know which codec its I/O pump should use.
pub(crate) async fn attach<S>(
    session: String,
    cwd: PathBuf,
    guest: Guest,
    stream: S,
    grace: Duration,
    lease: impl Send + 'static,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    anyhow::ensure!(
        policy::scoped(&session) && !session.starts_with(SWARM_CHILD_PREFIX),
        "not a serverless workspace"
    );
    let guest_id = guest.id;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let probe = Frame::ProbeEnv {
        id,
        working_dir: Some(cwd.clone()),
        health_only: false,
        wire_form_v1: true,
    };
    let response = tokio::time::timeout(Duration::from_secs(15), async {
        let mut bytes = Vec::new();
        Wire::Json.encode(&probe, &mut bytes)?;
        writer.write_all(&bytes).await?;
        writer.flush().await?;
        Wire::Json.read(&mut reader).await
    })
    .await
    .context("sandbox worker probe deadline")??;
    let Some(Frame::EnvInfo {
        id: reply_id,
        info,
        status_v1,
        wire_form_v1_ack,
    }) = response
    else {
        anyhow::bail!("sandbox worker probe failed");
    };
    anyhow::ensure!(
        id != 0 && reply_id == id && info.working_dir.as_ref() == Some(&cwd) && info.os == "linux",
        "sandbox worker is not ready"
    );
    // Pass through the original buffer, including bytes following the ACK.
    let (client, disconnected) = spawn_client_io(
        reader,
        writer,
        None,
        Some(NAME.into()),
        None,
        Wire::negotiated(wire_form_v1_ack),
    );
    anyhow::ensure!(
        client.guest.set(guest).is_ok(),
        "sandbox worker already has a guest identity"
    );
    anyhow::ensure!(client.touch(), "sandbox worker disconnected");
    if status_v1 {
        client.enable_status();
    }
    {
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.entry(session.clone()).or_default();
        anyhow::ensure!(
            !entry.envs.get(SLOT).is_some_and(EnvSlot::online),
            "sandbox is already attached"
        );
        if managed(&session) {
            entry.active = Some(SLOT.into());
        } else {
            anyhow::ensure!(
                entry.sandbox_turn.upgrade().is_some(),
                "Sandbox authorization expired."
            );
        }
        entry.envs.insert(
            SLOT.into(),
            EnvSlot {
                config: SessionWorkerConfig {
                    command: String::new(),
                    working_dir: Some(cwd),
                },
                client: Some(client.clone()),
                connected_at: Some(std::time::SystemTime::now()),
            },
        );
    }
    ENV_CHANGED.notify_waiters();
    let presence = managed(&session).then(|| {
        use jcode_serverless::gateway::{EnvironmentActivity, ExecutionTarget};
        EnvironmentActivity::connected(&session, ExecutionTarget::Sandbox(guest_id), &client.alive)
    });
    tokio::spawn(async move {
        let _presence = presence;
        let _lease = lease;
        tokio::select! {
            _ = disconnected => {},
            _ = client.retire_after_idle(grace) => {},
        }
        // A reconnect can beat the stale transport's EOF notification.
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        if envs
            .get(&session)
            .and_then(|entry| entry.envs.get(SLOT))
            .and_then(|slot| slot.client.as_ref())
            .is_some_and(|c| Arc::ptr_eq(c, &client))
        {
            remove_slot(&mut envs, &session);
        }
    });
    Ok(())
}
