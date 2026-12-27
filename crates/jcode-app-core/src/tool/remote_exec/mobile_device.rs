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
// Native session workers are sanitized to never contain ':'. A worker with
// the same display name can never stand in for this selector (or vice versa).
pub(crate) const OWNER_PREFIX: &str = "owner:";
const OFFLINE: &str = "Shared device unavailable. No command was run. Use env action=list, then explicitly switch to an available device or connect a sandbox.";

pub(crate) struct Inventory {
    pub(crate) rows: String,
    pub(crate) warning: String,
    pub(crate) active: bool,
}

struct Connection {
    device: MobileDevice,
    // Reserve a unique name before sending 101. A reservation is not routable.
    client: OnceLock<Arc<Client>>,
}

impl Connection {
    fn online(&self, workspace: &MobileWorkspace) -> Option<&Arc<Client>> {
        let client = self.client.get()?;
        (self.device.permits(workspace) && client.online()).then_some(client)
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
        if !authorized(workspace) {
            return Vec::new();
        }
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

    pub(crate) fn has_owner(&self, workspace: &MobileWorkspace) -> bool {
        self.visible(workspace)
            .iter()
            .any(|link| link.device.is_owner_device())
    }

    pub(crate) fn list(&self, workspace: &MobileWorkspace) -> Inventory {
        let visible = self.visible(workspace);
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let selected = envs
            .get(workspace.session())
            .filter(|entry| entry.permits(workspace))
            .and_then(|entry| entry.shared.as_ref())
            .filter(|s| s.workspace.same_turn(workspace))
            .and_then(|s| s.connection.as_ref());
        let mut rows = String::new();
        let mut active = false;
        let prefix = if dispatch::native(workspace.session()) {
            OWNER_PREFIX
        } else {
            ""
        };
        for link in visible {
            let mark = if selected.is_some_and(|s| Arc::ptr_eq(s, &link)) {
                active = true;
                " (active)"
            } else {
                ""
            };
            let owner = if link.device.is_owner_device() {
                " (owner-enrolled, no permission prompt needed)"
            } else {
                ""
            };
            rows.push_str(&format!(
                "\n- {prefix}{}{mark}: online{owner}",
                link.device.name()
            ));
        }
        // A lost selection is a warning, not another available device. The
        // same name may already belong to a new, unselected connection.
        let warning = match selected {
            Some(s) if s.online(workspace).is_none() => format!(
                "\nPreviously selected connection lost for {prefix}{}. Re-select explicitly before running tools.",
                s.device.name()
            ),
            _ => String::new(),
        };
        Inventory {
            rows,
            warning,
            active,
        }
    }

    pub(crate) async fn wait(&self, workspace: &MobileWorkspace, name: &str, seconds: u64) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds.clamp(1, 3600));
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !authorized(workspace) {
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
        let link = self
            .visible(workspace)
            .into_iter()
            .find(|c| c.device.name() == name);
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.get_mut(workspace.session()).context(OFFLINE)?;
        anyhow::ensure!(entry.permits(workspace), OFFLINE);
        let connection = link.context(OFFLINE)?;
        let client = connection.online(workspace).context(OFFLINE)?.clone();
        let cwd = connection.device.directory().to_owned();
        entry.shared = Some(Selection {
            workspace: workspace.clone(),
            connection: Some(connection),
        });
        drop(envs);
        client.observe(workspace.session(), false);
        Ok(cwd)
    }
}

impl SessionEnvs {
    fn permits(&self, workspace: &MobileWorkspace) -> bool {
        self.sandbox_turn
            .upgrade()
            .is_some_and(|permit| permit.allows_device(workspace))
    }
}

fn authorized(workspace: &MobileWorkspace) -> bool {
    SESSION_ENVS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(workspace.session())
        .is_some_and(|e| e.permits(workspace))
}

/// Route choice is only a hint. Both the private and native paths recheck
/// the actual binding under SESSION_ENVS through enqueue, without fallback.
pub(super) fn routed(session: &str) -> bool {
    sandbox::managed(session)
        || (dispatch::native(session)
            && SESSION_ENVS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(session)
                .is_some_and(|e| e.shared.is_some()))
}

/// A failed selection must not send the next tool to the previous target.
/// For native sessions shadow (do not overwrite) the persistent preference.
pub(crate) fn begin_selection(workspace: &MobileWorkspace, owner_request: bool) -> Result<()> {
    let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.get_mut(workspace.session()).context(OFFLINE)?;
    anyhow::ensure!(entry.permits(workspace), "Cloud authorization expired");
    if sandbox::managed(workspace.session()) {
        entry.active = None;
        entry.shared = None;
    } else if owner_request || entry.shared.is_some() {
        entry.shared = Some(Selection {
            workspace: workspace.clone(),
            connection: None,
        });
    }
    Ok(())
}

pub(super) struct Selection {
    workspace: MobileWorkspace,
    // None is a blocked native route, not permission to fall back.
    connection: Option<Arc<Connection>>,
}

enum Binding<'a> {
    Device(&'a MobileDevice, &'a MobileWorkspace),
    Sandbox(Option<&'a MobileWorkspace>),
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
    with_current(session, |client, cwd, binding| {
        let mut frame = call(cwd);
        let mut ticket = None;
        if let Binding::Device(device, workspace) = binding {
            let Frame::Call {
                name,
                session_id,
                working_dir,
                ..
            } = &mut frame
            else {
                anyhow::bail!(OFFLINE);
            };
            anyhow::ensure!(
                session_id == session
                    && ROUTED.contains(&name.as_str())
                    && working_dir.as_deref() == Some(device.directory()),
                OFFLINE
            );
            *session_id = device.frame_session(workspace).context(OFFLINE)?;
        } else if let Binding::Sandbox(Some(workspace)) = binding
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
    use_client: impl FnOnce(&Arc<Client>, Option<PathBuf>, Binding<'_>) -> Result<T>,
) -> Result<T> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let entry = envs.get(session).context(sandbox::NO_ENV)?;
    let permit = entry.sandbox_turn.upgrade().context(sandbox::NO_ENV)?;
    if let Some(selection) = &entry.shared {
        let link = selection.connection.as_ref().context(OFFLINE)?;
        anyhow::ensure!(
            selection.workspace.session() == session && permit.allows_device(&selection.workspace),
            OFFLINE
        );
        let client = link.online(&selection.workspace).context(OFFLINE)?;
        return use_client(
            client,
            Some(link.device.directory().to_owned()),
            Binding::Device(&link.device, &selection.workspace),
        );
    }
    anyhow::ensure!(
        sandbox::managed(session) && entry.active.as_deref() == Some(sandbox::SLOT),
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
        Binding::Sandbox(permit.workspace.as_ref().filter(|w| w.github_enabled())),
    )
}
