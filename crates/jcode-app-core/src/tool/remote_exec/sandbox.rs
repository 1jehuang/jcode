//! Explicitly started Cloud workers have one slot per tenant and chat. They are
//! never looked up in the local command pool or in a reverse-connected device.
use super::*;
use std::time::Duration;

pub(crate) const NO_ENV: &str = "No execution environment is attached. The tool was not run. If workspace access is needed, explicitly call the `env` tool with action=start to start or reuse a sandbox, then retry. Ordinary chat needs no sandbox.";
const NAME: &str = "sandbox";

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
    if managed(session) {
        if !allowed(name) {
            anyhow::bail!(
                "Tool `{name}` is unavailable in Cloud chat. For shell or file operations use the `env` tool with action=start and a supported workspace tool."
            );
        }
        if ROUTED.contains(&name) && client(session).is_none() {
            anyhow::bail!(NO_ENV);
        }
    }
    Ok(())
}

pub(super) fn client(session: &str) -> Option<(Arc<Client>, Option<PathBuf>)> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = envs.get(session)?.envs.get(NAME)?;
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
    anyhow::ensure!(managed(&session), "not a Cloud session");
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
            !entry.envs.values().any(EnvSlot::online),
            "sandbox is already attached"
        );
        entry.active = Some(NAME.into());
        entry.envs.insert(
            NAME.into(),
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
            .and_then(|entry| entry.envs.get(NAME))
            .and_then(|slot| slot.client.as_ref())
            .is_some_and(|c| Arc::ptr_eq(c, &client))
        {
            envs.remove(&session);
            ENV_CHANGED.notify_waiters();
        }
    });
    Ok(())
}
