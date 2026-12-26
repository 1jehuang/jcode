//! Opt-in Cloud laptop connections. Presence is account-scoped; authorization
//! to route a call is a separate, turn-local binding to one specific socket.
//! Native reverse workers and the process-wide command pool are never consulted.
use super::*;
use jcode_serverless::{
    TenantId,
    gateway::{MobileDevice, MobileDeviceHandler, MobileWorkspace},
};
use std::{collections::BTreeMap, sync::OnceLock, time::Duration};
use tokio::sync::Notify;

const MAX_DEVICES: usize = 8;
const OFFLINE: &str = "Shared device unavailable. No command was run. Use env action=list, then explicitly switch to an available device or connect a sandbox.";

struct Connection {
    device: MobileDevice,
    // Reserve a unique name before sending 101. A reservation is not routable.
    client: OnceLock<Arc<Client>>,
}

impl Connection {
    fn online(&self, workspace: &MobileWorkspace) -> Option<&Arc<Client>> {
        let client = self.client.get()?;
        (self.device.permits(workspace)
            && client.alive.load(Ordering::Acquire)
            && !client.frames.is_closed())
        .then_some(client)
    }
}

#[derive(Default)]
pub(crate) struct Pool {
    devices: StdMutex<HashMap<TenantId, BTreeMap<String, Arc<Connection>>>>,
    changed: Notify,
}

struct Registration<'a> {
    pool: &'a Pool,
    connection: Arc<Connection>,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let device = &self.connection.device;
        if let Some(client) = self.connection.client.get() {
            client.revoke();
        }
        let mut devices = self.pool.devices.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(links) = devices.get_mut(device.owner()) {
            links.remove(device.name());
            if links.is_empty() {
                devices.remove(device.owner());
            }
        }
        self.pool.changed.notify_waiters();
    }
}

impl Pool {
    fn reserve(&self, device: MobileDevice) -> Option<Registration<'_>> {
        let mut devices = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        let links = devices.entry(device.owner().clone()).or_default();
        if links.len() >= MAX_DEVICES
            || links
                .keys()
                .any(|name| name.eq_ignore_ascii_case(device.name()))
        {
            return None;
        }
        let connection = Arc::new(Connection {
            device,
            client: OnceLock::new(),
        });
        links.insert(connection.device.name().to_owned(), connection.clone());
        Some(Registration {
            pool: self,
            connection,
        })
    }

    pub(crate) fn handler(self: &Arc<Self>) -> MobileDeviceHandler {
        let pool = self.clone();
        Arc::new(move |device, mut stream| {
            let pool = pool.clone();
            Box::pin(async move {
                let Some(registration) = pool.reserve(device) else {
                    return MobileDevice::reject(&mut stream).await;
                };
                let connection = &registration.connection;
                let device = &connection.device;
                device.accept(&mut stream).await?;
                let (reader, writer) = stream.into_split();
                let (client, mut disconnected) =
                    spawn_client_io(reader, writer, None, Some(device.name().to_owned()), None);
                let client = connection.client.get_or_init(|| client);
                let _presence = device.presence(&client.alive);
                pool.changed.notify_waiters();
                let expiration = tokio::time::sleep(device.remaining());
                tokio::pin!(expiration);
                loop {
                    tokio::select! {
                        _ = &mut disconnected => break,
                        _ = &mut expiration => break,
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {
                            // During a rolling deployment an idle CLI reconnects to
                            // the new generation. Don't sever an attached turn.
                            if device.draining() && Arc::strong_count(connection) == 2 && client.release_if_idle().is_ok() {
                                break;
                            }
                        }
                    }
                }
                Ok(())
            })
        })
    }

    fn visible(&self, workspace: &MobileWorkspace) -> Vec<Arc<Connection>> {
        self.devices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(workspace.tenant())
            .into_iter()
            .flat_map(|links| links.values())
            .filter(|link| link.online(workspace).is_some())
            .cloned()
            .collect()
    }

    pub(crate) fn list(&self, workspace: &MobileWorkspace) -> (String, String) {
        let visible = self.visible(workspace);
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let selected = envs
            .get(workspace.session())
            .and_then(|entry| entry.shared.as_ref());
        let mut result = String::new();
        for link in visible {
            let active = if selected.is_some_and(|s| Arc::ptr_eq(&s.connection, &link)) {
                " (active)"
            } else {
                ""
            };
            result.push_str(&format!("\n- {}{active}: online", link.device.name()));
        }
        // A lost selection is a warning, not another available device. The
        // same name may already belong to a new, unselected connection.
        let warning = match selected {
            Some(s) if s.connection.online(workspace).is_none() => format!(
                "\nPreviously selected connection lost for {}. Re-select explicitly before running tools.",
                s.connection.device.name()
            ),
            _ => String::new(),
        };
        (result, warning)
    }

    pub(crate) async fn wait(&self, workspace: &MobileWorkspace, name: &str, seconds: u64) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.clamp(1, 3600));
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !workspace.is_live() {
                return false;
            }
            if self
                .visible(workspace)
                .iter()
                .any(|c| c.device.name() == name)
            {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return false;
            }
        }
    }

    pub(crate) fn select(&self, workspace: &MobileWorkspace, name: &str) -> Result<PathBuf> {
        anyhow::ensure!(
            workspace.is_live() && workspace.mobile_id().is_some(),
            "Cloud authorization expired"
        );
        let link = self
            .visible(workspace)
            .into_iter()
            .find(|c| c.device.name() == name);
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.get_mut(workspace.session()).context(OFFLINE)?;
        let _permit = entry.sandbox_turn.upgrade().context(OFFLINE)?;
        let connection = link.context(OFFLINE)?;
        let client = connection.online(workspace).context(OFFLINE)?.clone();
        let cwd = connection.device.directory().to_owned();
        entry.shared = Some(Selection {
            workspace: workspace.clone(),
            connection,
        });
        drop(envs);
        client.observe(workspace.session(), false);
        Ok(cwd)
    }
}

/// Clear only the current turn's route. The previous target may still be
/// serving an earlier call, but cannot be used as an implicit fallback.
pub(crate) fn begin_selection(workspace: &MobileWorkspace) -> Result<()> {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(
        workspace.is_live() && workspace.mobile_id().is_some(),
        "Cloud authorization expired"
    );
    let entry = envs.get_mut(workspace.session()).context(OFFLINE)?;
    let _permit = entry.sandbox_turn.upgrade().context(OFFLINE)?;
    entry.active = None;
    entry.shared = None;
    Ok(())
}

pub(super) struct Selection {
    workspace: MobileWorkspace,
    connection: Arc<Connection>,
}

/// Used for routed calls and for usage reporting only. Never share a device
/// with an inference callback, hook, swarm alias, or a later turn.
pub(super) fn current(session: &str) -> Result<(Arc<Client>, Option<PathBuf>)> {
    with_current(session, |client, cwd, _| Ok((client.clone(), cwd)))
}

/// Select the socket, turn and directory under one lock. Never put the
/// temporary Git config into model input, a device share or a warm slot.
pub(super) fn submit(
    session: &str,
    call: impl FnOnce(Option<PathBuf>) -> Frame,
) -> Result<(Arc<Client>, transport::Request)> {
    with_current(session, |client, cwd, github| {
        let mut frame = call(cwd);
        let mut ticket = None;
        if let Some(workspace) = github
            && client.guest.get().is_some()
            && let Frame::Call { name, input, .. } = &mut frame
            && name == "bash"
            && let Some(Value::String(command)) = input.get_mut("command")
        {
            ticket = workspace.github_command(command);
        }
        let request = client.submit_with_ticket(frame, ticket)?;
        Ok((client.clone(), request))
    })
}

impl Frame {
    // A process listing can also reflect a *different* command's current
    // ticket. Redact all such values, even from an unlinked guest command.
    pub(super) fn redact_git_tickets(&mut self) {
        static TICKETS: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"jcgit_[a-fA-F0-9]{32}").unwrap());
        let redact = |text: &mut String| {
            if let std::borrow::Cow::Owned(clean) = TICKETS.replace_all(text, "[redacted]") {
                *text = clean;
            }
        };
        if let Frame::Result {
            output,
            title,
            error,
            metadata,
            ..
        } = self
        {
            redact(output);
            for text in title.iter_mut().chain(error.iter_mut()) {
                redact(text);
            }
            if let Some(value) = metadata {
                let json = value.to_string();
                if let std::borrow::Cow::Owned(clean) = TICKETS.replace_all(&json, "[redacted]") {
                    *value = serde_json::from_str(&clean).unwrap_or_default();
                }
            }
        }
    }
}

fn with_current<T>(
    session: &str,
    use_client: impl FnOnce(&Arc<Client>, Option<PathBuf>, Option<&MobileWorkspace>) -> Result<T>,
) -> Result<T> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.get(session).context(sandbox::NO_ENV)?;
    let permit = entry.sandbox_turn.upgrade().context(sandbox::NO_ENV)?;
    if let Some(selection) = &entry.shared {
        let link = &selection.connection;
        anyhow::ensure!(selection.workspace.session() == session, OFFLINE);
        let client = link.online(&selection.workspace).context(OFFLINE)?;
        return use_client(client, Some(link.device.directory().to_owned()), None);
    }
    anyhow::ensure!(
        entry.active.as_deref() == Some(sandbox::SLOT),
        sandbox::NO_ENV
    );
    let slot = entry
        .envs
        .get(sandbox::SLOT)
        .filter(|s| s.online())
        .context(sandbox::NO_ENV)?;
    use_client(
        slot.client.as_ref().context(sandbox::NO_ENV)?,
        slot.config.working_dir.clone(),
        permit.github.as_ref(),
    )
}
