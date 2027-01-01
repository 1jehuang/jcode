//! Opt-in Cloud laptop connections. Presence is account-scoped; authorization
//! to route a call is a separate, turn-local binding to one specific socket.
//! Native reverse workers and the process-wide command pool are never consulted.
use super::*;
use jcode_serverless::{
    TenantId,
    gateway::{MobileDevice, MobileDeviceHandler, MobileWorkspace},
};
use std::{
    collections::BTreeMap,
    sync::{OnceLock, Weak},
    time::Duration,
};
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
    pub(super) targets: Vec<status::Target>,
}

struct Connection {
    device: MobileDevice,
    pool: Weak<Pool>,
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

impl Registration<'_> {
    fn retire_if_unselected(&self, retire: impl FnOnce() -> bool) -> bool {
        // The owner may be listed later in the same turn. Only negotiated
        // laptops can also reach the new front while this link stays here.
        // Never hold SESSION_ENVS while taking the device pool lock.
        if self.connection.device.supports_drain_notices() {
            let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
            for (session, entry) in envs.iter() {
                if let Some(permit) = entry.sandbox_turn.upgrade()
                    && permit.roll_pool.ptr_eq(&self.connection.pool)
                    && let Some(workspace) = &permit.workspace
                    && workspace.tenant() == self.connection.device.owner()
                    && workspace.session() == session
                    && permit.allows_device(workspace)
                    && self.connection.online(workspace).is_some()
                {
                    return false;
                }
            }
        }
        // visible() pins a candidate under this lock before select() can use it.
        // If only the pool and this registration own the connection, keep new
        // pins out until release_if_idle has marked the client offline.
        let _devices = self.pool.devices.lock().unwrap_or_else(|e| e.into_inner());
        Arc::strong_count(&self.connection) == 2 && retire()
    }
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
    fn reserve(self: &Arc<Self>, device: MobileDevice) -> Option<Registration<'_>> {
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
            pool: Arc::downgrade(self),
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
                let (client, mut disconnected) = spawn_client_io(
                    BufReader::new(reader),
                    writer,
                    None,
                    Some(device.name().to_owned()),
                    None,
                    Wire::negotiated(device.uses_form_v1()),
                );
                if device.supports_running_receipts() {
                    client.enable_device_revoke();
                }
                let client = connection.client.get_or_init(|| client);
                if device.supports_status() {
                    client.enable_status();
                }
                let _presence = device.presence(&client.alive);
                pool.changed.notify_waiters();
                // The authenticated upgrade owns the renewable deadline. A
                // second, fixed timer here would tear down a renewed link.
                let notices = device.supports_drain_notices();
                let poll = Duration::from_secs(if notices { 1 } else { 10 });
                let mut announced = false;
                loop {
                    tokio::select! {
                        _ = &mut disconnected => break,
                        _ = tokio::time::sleep(poll) => {
                            let draining = device.draining();
                            if notices && draining != announced {
                                // Tell the laptop even if a long turn owns this connection.
                                // The old channel still serves that turn until normal release.
                                client.frames.send(Frame::DeviceDrain { draining })?;
                                announced = draining;
                                continue;
                            }
                            if draining
                                && registration.retire_if_unselected(|| client.release_if_idle().is_ok())
                            {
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
        let mut targets = Vec::new();
        let mut active = false;
        let prefix = if dispatch::native(workspace.session()) {
            OWNER_PREFIX
        } else {
            ""
        };
        for link in visible {
            let is_selected = selected.is_some_and(|s| Arc::ptr_eq(s, &link));
            let mark = if is_selected {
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
            let name = format!("{prefix}{}", link.device.name());
            rows.push_str(&format!("\n- {name}{mark}: online{owner}"));
            if let Some(client) = link.online(workspace)
                && let Some(session_id) = link.device.frame_session(workspace)
            {
                targets.push(status::Target {
                    name,
                    active: is_selected,
                    client: Some(client.clone()),
                    session_id,
                });
            }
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
            targets,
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

/// A native resume cannot carry an account bearer. Preserve the option to
/// select a live owner computer by finishing on the original executor, even
/// if the submitting worker is still selected at this tool boundary.
pub(crate) fn defer_owner_handoff(session: &str) -> bool {
    if !dispatch::native(session) {
        return false;
    }
    let permit = SESSION_ENVS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session)
        .and_then(|entry| entry.sandbox_turn.upgrade());
    permit.is_some_and(|permit| {
        let (Some(pool), Some(workspace)) = (permit.roll_pool.upgrade(), &permit.workspace) else {
            return false;
        };
        // visible() rechecks the current turn identity, scope and both leases.
        workspace.session() == session
            && pool
                .visible(workspace)
                .iter()
                .any(|link| link.device.supports_drain_notices())
    })
}

pub(super) fn authorized(workspace: &MobileWorkspace) -> bool {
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

impl Selection {
    /// A recovery hint, not a binding. A namesake could be a different
    /// computer, so list and check ownership before a new explicit switch.
    pub(super) fn lost_owner(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|link| link.device.is_owner_device())
    }
}

enum Binding<'a> {
    Device(
        &'a Arc<Connection>,
        &'a MobileWorkspace,
        &'a Weak<sandbox::Permit>,
    ),
    Sandbox(Option<&'a MobileWorkspace>),
}

/// Not a routing binding. Only the exact turn that dispatched Bash may
/// retrieve its terminal output. Retaining a Request cannot keep
/// either the turn permit or the selected connection alive.
pub(super) struct ReturnPath {
    source: Weak<Connection>,
    turn: Weak<sandbox::Permit>,
}

// If Stop wins before the lookup is enqueued, the old socket can no longer
// deliver Cancel. Send only a retraction to its authenticated successor. The
// worker also has its own cutoff, independent of this gateway or its clock.
struct Unclaimed<'a> {
    source: &'a Arc<Connection>,
    id: u64,
    session: Option<String>,
    until: tokio::time::Instant,
}

impl Drop for Unclaimed<'_> {
    fn drop(&mut self) {
        let Some(session_id) = self.session.take() else {
            return;
        };
        let until = self.until;
        if !self.source.device.supports_running_receipts() || tokio::time::Instant::now() >= until {
            return;
        }
        let Some(pool) = self.source.pool.upgrade() else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let source = self.source.clone();
        let id = self.id;
        runtime.spawn(async move {
            loop {
                let changed = pool.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if tokio::time::Instant::now() >= until {
                    return;
                }
                let client = pool
                    .devices
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(source.device.owner())
                    .into_iter()
                    .flat_map(|links| links.values())
                    .find(|link| {
                        link.device.supports_running_receipts()
                            && link.device.returns_receipts_for(&source.device)
                    })
                    .and_then(|link| link.client.get())
                    .cloned();
                if let Some(client) = client {
                    if client
                        .frames
                        .send(Frame::ReceiptCancel { id, session_id })
                        .is_err()
                    {
                        crate::logging::debug("Owner link closed before receipt cancellation");
                    }
                    return;
                }
                if tokio::time::timeout_at(until, changed).await.is_err() {
                    return;
                }
            }
        });
    }
}

impl ReturnPath {
    // Serialize the nonblocking enqueue with turn teardown and selection
    // changes, just as for Call. Never hold the selection lock over I/O.
    fn while_selected<T>(
        &self,
        workspace: &MobileWorkspace,
        use_selection: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.get(workspace.session())?;
        let link = entry.shared.as_ref()?.connection.as_ref()?;
        if !entry.sandbox_turn.ptr_eq(&self.turn)
            || !entry.permits(workspace)
            || !self.source.ptr_eq(&Arc::downgrade(link))
            || !link.device.permits(workspace)
        {
            return None;
        }
        use_selection()
    }

    pub(super) async fn lookup(self, id: u64) -> Option<Frame> {
        let source = self.source.upgrade()?;
        let pool = source.pool.upgrade()?;
        let workspace = self.turn.upgrade()?.workspace.clone()?;
        let session_id = source.device.frame_session(&workspace)?;
        let reconnect_by = tokio::time::Instant::now() + MobileDevice::RECONNECT;
        let mut unclaimed = Unclaimed {
            source: &source,
            id,
            session: Some(session_id.clone()),
            until: reconnect_by,
        };
        let next = loop {
            let changed = pool.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            self.while_selected(&workspace, || Some(()))?;
            if tokio::time::Instant::now() >= reconnect_by {
                return None;
            }
            if let Some(link) = pool
                .visible(&workspace)
                .into_iter()
                .find(|link| link.device.name() == source.device.name())
            {
                break link;
            }
            if tokio::time::timeout_at(reconnect_by, changed)
                .await
                .is_err()
            {
                return None;
            }
        };
        if !next.device.returns_receipts_for(&source.device)
            || next.device.frame_session(&workspace)? != session_id
        {
            return None;
        }
        // RPC IDs are process-wide and never reused on this gateway. A
        // lookup has no command, working directory or execution fallback.
        let mut query = self.while_selected(&workspace, || {
            match next
                .online(&workspace)?
                .submit(Frame::ReceiptLookup { id, session_id })
            {
                Ok(query) => Some(query),
                Err(_) => None, // Leave the cancellation guard armed.
            }
        })?;
        // From this point the query's Drop sends a normal in-order Cancel.
        unclaimed.session = None;
        // Ten seconds to find the device, not ten seconds to finish Bash.
        // The original request still enforces its initial absolute deadline.
        let wait = if source.device.supports_running_receipts()
            && next.device.supports_running_receipts()
        {
            source.device.remaining()
        } else {
            reconnect_by.saturating_duration_since(tokio::time::Instant::now())
        };
        let receipt = query.recv(wait);
        tokio::pin!(receipt);
        let reply = loop {
            tokio::select! {
                result = &mut receipt => match result { Ok(frame) => break frame, Err(_) => return None },
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    // Dropping the lookup sends Cancel, including on loss of
                    // the original turn, revocation or a changed selection.
                    self.while_selected(&workspace, || next.online(&workspace).map(|_| ()))?;
                }
            }
        };
        self.while_selected(&workspace, || {
            (reply.completed_owner_bash() && next.device.permits(&workspace)).then_some(reply)
        })
    }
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
        let request = match binding {
            Binding::Device(link, workspace, owner) => {
                let device = &link.device;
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
                client.submit(frame).map(|mut request| {
                    if request.bash && device.supports_receipts() {
                        request.return_path = Some(ReturnPath {
                            source: Arc::downgrade(link),
                            turn: owner.clone(),
                        });
                    }
                    request
                })?
            }
            Binding::Sandbox(workspace) => submit_sandbox(session, client, workspace, frame)?,
        };
        Ok((client.clone(), request))
    })
}

/// Shared last hop for private guest slots only. The caller holds the
/// selection lock through enqueue. Never derive a guest from the tool input.
pub(super) fn submit_sandbox(
    session: &str,
    client: &Arc<Client>,
    workspace: Option<&MobileWorkspace>,
    mut frame: Frame,
) -> Result<transport::Request> {
    let mut ticket = None;
    if let Frame::Call {
        name,
        input,
        session_id,
        ..
    } = &mut frame
        && name == "bash"
        && let Some(Value::String(command)) = input.get_mut("command")
        && let Some(workspace) = workspace.filter(|w| w.github_enabled())
    {
        anyhow::ensure!(
            session_id == session && workspace.session() == session,
            OFFLINE
        );
        let guest = client
            .guest
            .get()
            .and_then(|g| g.github.as_ref())
            .context(OFFLINE)?;
        ticket = Some(
            workspace
                .github_command(guest, command)
                .context("GitHub authorization expired or unavailable. No command was run.")?,
        );
    }
    client.submit_with_ticket(frame, ticket)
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
            Binding::Device(link, &selection.workspace, &entry.sandbox_turn),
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
        Binding::Sandbox(permit.workspace.as_ref()),
    )
}

#[cfg(test)]
#[path = "mobile_device_drain_tests.rs"]
mod drain_tests;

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
