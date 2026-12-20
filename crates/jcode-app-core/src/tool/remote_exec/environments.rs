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
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        let Ok(target) = swarm_target(session_id) else {
            return Vec::new();
        };
        return list_envs(&target.parent)
            .into_iter()
            .filter(|env| env.name == target.name)
            .map(|env| EnvStatus {
                active: true,
                ..env
            })
            .collect();
    }
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = envs.get(session_id) else {
        return Vec::new();
    };
    entry
        .envs
        .iter()
        .map(|(name, slot)| EnvStatus {
            name: name.clone(),
            online: slot.online(),
            active: entry.active.as_deref() == Some(name),
            working_dir: slot.config.working_dir.clone(),
            connected_secs_ago: slot
                .connected_at
                .map(|t| t.elapsed().map_or(0, |d| d.as_secs())),
        })
        .collect()
}

/// Make `name` the active execution environment for `session_id`.
pub async fn switch_env(session_id: &str, name: &str) -> Result<EnvStatus> {
    anyhow::ensure!(
        !session_id.starts_with(SWARM_CHILD_PREFIX) && !sandbox::managed(session_id),
        "this session is pinned to its attached worker"
    );
    let (config, client) = {
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.get_mut(session_id).with_context(|| {
            "no execution environments are registered for this session".to_string()
        })?;
        let slot = entry.envs.get(name).with_context(|| {
            format!(
                "unknown execution environment `{name}`. Known: {}",
                entry.envs.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
        if !slot.online() {
            anyhow::bail!(
                "execution environment `{name}` is offline. Use `env wait` with name=`{name}` to wait for it."
            );
        }
        let out = (slot.config.clone(), slot.client.clone());
        entry.active = Some(name.to_string());
        out
    };
    {
        let mut map = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(session_id.to_string(), config);
    }
    if let Some(client) = client {
        CLIENTS.lock().await.insert(session_id.to_string(), client);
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
