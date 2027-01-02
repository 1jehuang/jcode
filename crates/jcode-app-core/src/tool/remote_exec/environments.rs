use super::*;

/// Public view of one execution environment.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EnvStatus {
    pub name: String,
    pub online: bool,
    pub active: bool,
    pub working_dir: Option<PathBuf>,
    pub connected_secs_ago: Option<u64>,
}

/// List the execution environments known for `session_id`.
pub fn list_envs(session_id: &str) -> Vec<EnvStatus> {
    snapshot(session_id)
        .into_iter()
        .map(|(env, _)| env)
        .collect()
}

/// Capture the socket together with its public state. Never resolve a listed
/// name again to decide which worker receives an observation.
pub(super) fn snapshot(session_id: &str) -> Vec<(EnvStatus, Option<Arc<Client>>)> {
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        let Ok(target) = swarm_target(session_id) else {
            return Vec::new();
        };
        return snapshot(&target.parent)
            .into_iter()
            .filter(|(env, _)| env.name == sandbox::display_name(&target.name))
            .map(|(env, client)| {
                (
                    EnvStatus {
                        active: true,
                        ..env
                    },
                    client,
                )
            })
            .collect();
    }
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = envs.get(session_id) else {
        return Vec::new();
    };
    let mut statuses = entry
        .envs
        .iter()
        .filter(|(name, _)| {
            name.as_str() != sandbox::SLOT
                || sandbox::managed(session_id)
                || entry.sandbox_turn.upgrade().is_some()
        })
        .map(|(name, slot)| {
            (
                EnvStatus {
                    name: sandbox::display_name(name).to_owned(),
                    online: slot.online(),
                    active: entry.active_slot() == Some(name.as_str()),
                    working_dir: slot.config.working_dir.clone(),
                    connected_secs_ago: slot
                        .connected_at
                        .map(|t| t.elapsed().map_or(0, |d| d.as_secs())),
                },
                slot.client.clone(),
            )
        })
        .collect::<Vec<_>>();
    if entry.active_slot() == Some(sandbox::SLOT) && !statuses.iter().any(|(slot, _)| slot.active) {
        statuses.push((
            EnvStatus {
                name: sandbox::NAME.into(),
                online: false,
                active: true,
                working_dir: None,
                connected_secs_ago: None,
            },
            None,
        ));
    }
    statuses
}

/// Make `name` the active execution environment for `session_id`.
pub async fn switch_env(session_id: &str, name: &str) -> Result<EnvStatus> {
    anyhow::ensure!(
        !session_id.starts_with(SWARM_CHILD_PREFIX) && !sandbox::managed(session_id),
        "this session is pinned to its attached worker"
    );
    if matches!(name, sandbox::SLOT | sandbox::NAME) {
        anyhow::ensure!(
            sandbox::native_recovery(session_id),
            "Sandbox selection is unavailable on this turn."
        );
        anyhow::bail!("Use env action=sandbox to select a sandbox.");
    }
    let client = {
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.get_mut(session_id).with_context(|| {
            "no execution environments are registered for this session".to_string()
        })?;
        let slot = entry.envs.get(name).with_context(|| {
            format!(
                "unknown execution environment `{name}`. Known: {}",
                entry
                    .envs
                    .keys()
                    .filter(|key| key.as_str() != sandbox::SLOT)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        if !slot.online() {
            anyhow::bail!(
                "execution environment `{name}` is offline. Use `env wait` with name=`{name}` to wait for it."
            );
        }
        SESSION_WORKERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id.to_owned(), slot.config.clone());
        entry.active = Some(name.to_string());
        entry.shared = None;
        slot.client.clone()
    };
    if let Some(client) = client {
        if !dispatch::native(session_id) {
            CLIENTS
                .lock()
                .await
                .insert(session_id.to_string(), client.clone());
        }
        client.observe(session_id, false);
    }
    ENV_CHANGED.notify_waiters();
    list_envs(session_id)
        .into_iter()
        .find(|e| e.name == name)
        .context("environment vanished during switch")
}

/// Outcome of [`wait_for_env`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvWaitOutcome {
    Online(EnvStatus),
    TimedOut,
}

/// Wait without polling until `name` (or, with `None`, any environment) is
/// online. Returns immediately when it already is.
pub async fn wait_for_env(
    session_id: &str,
    name: Option<&str>,
    timeout: std::time::Duration,
) -> EnvWaitOutcome {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let notified = ENV_CHANGED.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(found) = list_envs(session_id)
            .into_iter()
            .find(|e| e.online && name.is_none_or(|n| e.name == n))
        {
            return EnvWaitOutcome::Online(found);
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return EnvWaitOutcome::TimedOut;
        }
    }
}
