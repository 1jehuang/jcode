//! Explicitly started Cloud workers have one slot per tenant and chat. They are
//! never looked up in the local command pool or in a reverse-connected device.
use super::*;
use std::time::Duration;

#[cfg(test)]
mod tests;

pub(crate) const NO_ENV: &str = "No execution environment is attached. The tool was not run. If workspace access is needed, explicitly call the `env` tool with action=sandbox to connect a sandbox, then issue the unrun call. Ordinary chat needs no sandbox.";
pub(crate) const NAME: &str = "sandbox";
// Never allow a reverse worker to claim this slot. ':' cannot occur in a
// sanitized device name. Only a privately probed broker stream can fill it.
pub(super) const SLOT: &str = ":sandbox";

pub(super) fn display_name(name: &str) -> &str {
    if name == SLOT { NAME } else { name }
}

/// Direct phone turns have no device route. Native serverless turns can
/// select the managed slot without changing their submitting worker.
pub(crate) fn selected(session: &str) -> bool {
    managed(session)
        || SESSION_ENVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
            .is_some_and(|entry| entry.active.as_deref() == Some(SLOT))
}

/// Only the live authenticated turn owns this permit. Retaining a session
/// selection across reconnects does not grant a legacy caller access to it.
#[must_use]
pub(crate) struct Turn {
    session: String,
    permit: Arc<()>,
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
            if entry.envs.is_empty() && entry.active.is_none() {
                envs.remove(&self.session);
            }
        }
    }
}

pub(crate) fn enter(session: &str, selected: bool, authorized: bool) -> Turn {
    let permit = Arc::new(());
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.entry(session.to_owned()).or_default();
    entry.sandbox_turn = if authorized {
        Arc::downgrade(&permit)
    } else {
        Default::default()
    };
    if selected {
        entry.active = Some(SLOT.into());
    } else if entry.active.as_deref() == Some(SLOT) {
        entry.active = None;
    }
    Turn {
        session: session.to_owned(),
        permit,
    }
}

pub(crate) fn select(session: &str) {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    envs.entry(session.to_owned()).or_default().active = Some(SLOT.into());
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
    entry.envs.remove(SLOT);
    if managed(session) {
        envs.remove(session);
    }
    ENV_CHANGED.notify_waiters();
    Ok(true)
}

pub(crate) fn managed(session: &str) -> bool {
    session
        .split_once("::")
        .is_some_and(|(_, id)| id.starts_with("mobile::"))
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
}

pub(crate) fn check(session: &str, name: &str) -> Result<()> {
    if managed(session) && !allowed(name) {
        anyhow::bail!(
            "Tool '{name}' is unavailable in Cloud chat. For shell or file operations use env action=sandbox and a supported workspace tool."
        );
    }
    if !ROUTED.contains(&name) || !policy::scoped(session) {
        return Ok(());
    }
    if managed(session) {
        anyhow::ensure!(client(session).is_some(), NO_ENV);
        return Ok(());
    }
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = envs.get(session) {
        let authorized = entry.sandbox_turn.upgrade().is_some();
        if entry.active.as_deref() == Some(SLOT) && !authorized {
            anyhow::bail!(
                "Sandbox access needs a fresh authenticated turn. No tool was run. Switch to a connected device explicitly to leave this workspace."
            );
        }
        // Do not spend the device reconnect timeout (or start a guest) on a
        // cold workspace. The agent can wait, switch or choose a sandbox.
        if authorized
            && !entry
                .active
                .as_ref()
                .and_then(|n| entry.envs.get(n))
                .is_some_and(EnvSlot::online)
        {
            anyhow::bail!(NO_ENV);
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

/// Only explicit starts refresh the grace period. Merely listing environments
/// or observing execution status must never keep an unused guest alive.
pub(crate) fn reuse(session: &str) -> bool {
    client(session).is_some_and(|(client, _)| client.touch())
}

/// Probe privately before publishing the stream. EOF, timeout, and cancellation
/// during startup all drop the only strong reference to the worker pump.
pub(crate) async fn attach<S>(
    session: String,
    cwd: PathBuf,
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
    let (reader, writer) = tokio::io::split(stream);
    let (client, disconnected) = spawn_client_io(reader, writer, None, Some(NAME.into()), None);
    let mut probe = client.submit(Frame::ProbeEnv {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        working_dir: Some(cwd.clone()),
    })?;
    let Frame::EnvInfo { info, .. } = probe.recv(Duration::from_secs(15)).await? else {
        anyhow::bail!("sandbox worker probe failed");
    };
    anyhow::ensure!(
        info.working_dir.as_ref() == Some(&cwd) && info.os == "linux" && client.touch(),
        "sandbox worker is not ready"
    );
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
    tokio::spawn(async move {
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
            if managed(&session) {
                envs.remove(&session);
            } else if let Some(entry) = envs.get_mut(&session) {
                entry.envs.remove(SLOT);
            }
            ENV_CHANGED.notify_waiters();
        }
    });
    Ok(())
}
