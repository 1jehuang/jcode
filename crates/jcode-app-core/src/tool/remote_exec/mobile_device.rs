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

fn redact_ticket_text(text: &mut String) {
    static TICKETS: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(r"jcgit_[a-fA-F0-9]{32}").inspect_err(|_| {
                crate::logging::warn(
                    "Cannot initialize device Git ticket matcher, withholding suspect fields",
                );
            })
        });
    if !text.contains("jcgit_") {
        return;
    }
    let Ok(tickets) = TICKETS.as_ref() else {
        // A broken matcher must never expose a possible credential.
        *text = "[redacted]".into();
        return;
    };
    if let std::borrow::Cow::Owned(clean) = tickets.replace_all(text, "[redacted]") {
        *text = clean;
    }
}

// Redact keys as well as values without serializing and reparsing the
// receipt. In particular, keep exit codes and handoff flags intact.
fn redact_ticket_metadata(value: &mut Value) {
    match value {
        Value::String(text) => redact_ticket_text(text),
        Value::Array(items) => items.iter_mut().for_each(redact_ticket_metadata),
        Value::Object(fields) => {
            fields.values_mut().for_each(redact_ticket_metadata);
            if fields.keys().any(|key| key.contains("jcgit_")) {
                for (mut key, value) in std::mem::take(fields) {
                    redact_ticket_text(&mut key);
                    fields.insert(key, value);
                }
            }
        }
        _ => {}
    }
}

impl Frame {
    // A process listing can also reflect a *different* command's current
    // ticket. Redact all such values, even from an unlinked guest command.
    pub(super) fn redact_git_tickets(&mut self) {
        if let Frame::Result {
            output,
            title,
            error,
            metadata,
            ..
        } = self
        {
            redact_ticket_text(output);
            for text in title.iter_mut().chain(error.iter_mut()) {
                redact_ticket_text(text);
            }
            if let Some(value) = metadata {
                redact_ticket_metadata(value);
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

#[cfg(test)]
mod tests {
    use super::Frame;
    use serde_json::json;

    #[test]
    fn redaction_covers_other_tickets_and_nested_keys_without_losing_the_receipt() {
        let ticket = format!("jcgit_{}", "aB09".repeat(8));
        let other = format!("jcgit_{}", "f".repeat(32));
        let mut result = Frame::Result {
            id: 1,
            output: format!("α{ticket}{other}β"),
            title: Some(format!("git {ticket}")),
            error: Some(format!("failed {other}")),
            images: Vec::new(),
            metadata: Some(json!({
                "exit_code": 17,
                "timeout_promoted": false,
                "nested": [{ (ticket): other }, "jcgit_short", null],
            })),
        };
        result.redact_git_tickets();
        let Frame::Result {
            output,
            title,
            error,
            metadata,
            ..
        } = result
        else {
            unreachable!()
        };
        assert_eq!(output, "α[redacted][redacted]β");
        assert_eq!(title.as_deref(), Some("git [redacted]"));
        assert_eq!(error.as_deref(), Some("failed [redacted]"));
        assert_eq!(
            metadata,
            Some(json!({
                "exit_code": 17,
                "timeout_promoted": false,
                "nested": [{ "[redacted]": "[redacted]" }, "jcgit_short", null],
            }))
        );
    }
}
