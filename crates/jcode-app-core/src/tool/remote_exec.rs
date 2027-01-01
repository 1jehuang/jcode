//! Remote execution seam: run workspace tools in a separate execution
//! environment while the agent runtime (model loop, session state, hooks,
//! telemetry, context guard) stays where it is.
//!
//! The runtime sets `JCODE_EXEC_WORKER` to a shell command whose stdin/stdout
//! speak the newline-delimited JSON protocol below. The command is the whole
//! transport contract, so the same runtime can target a local process
//! (`jcode server exec-worker`), a container (`docker exec -i box jcode server
//! exec-worker`), an SSH host, or a serverless sandbox behind a relay.
//!
//! Only tools that touch the workspace are routed. Everything else (todo,
//! swarm, memory, web search, MCP, batch fanout) keeps running in the runtime,
//! and `batch` subcalls are routed individually because they dispatch through
//! the registry.
//!
//! There is no interactive stdin forwarding. Hosted Bash keeps its receipt
//! on the issuing connection. A legacy promotion is not a receipt. Only a
//! verified terminal result from that same device can resolve it.
use super::{Registry, Tool, ToolContext, ToolExecutionMode, ToolImage, ToolOutput};
use anyhow::{Context, Result};
use jcode_serverless::gateway::LiveBashHandoff;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

mod receipt_images;
pub(crate) use receipt_images::ReceiptImages;

/// Shell command that starts the execution worker.
pub const WORKER_ENV: &str = "JCODE_EXEC_WORKER";
/// Working directory inside the execution environment. Replaces the runtime's
/// own working directory, which usually does not exist there.
pub const WORKDIR_ENV: &str = "JCODE_EXEC_WORKDIR";
/// Name a reverse-connected worker announces for its execution environment.
/// Defaults to the machine hostname.
pub const ENV_NAME_ENV: &str = "JCODE_EXEC_ENV_NAME";

/// Per-session worker binding (used by multi-session / multi-tenant runtimes
/// to attach each session to its own sandbox without relying on process-wide env).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorkerConfig {
    pub command: String,
    pub working_dir: Option<PathBuf>,
}

/// Environment snapshot reported by an execution worker via `ProbeEnv`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkerEnvInfo {
    pub os: String,
    pub arch: String,
    pub hostname: Option<String>,
    pub working_dir: Option<PathBuf>,
    pub git_branch: Option<String>,
}

/// Outcome of a shell hook executed inside the remote execution environment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteHookOutcome {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Tools whose effects belong to the workspace.
///
/// `bg` is deliberately absent. Background tasks are owned by the runtime:
/// a slow remote call is an ordinary future there, so the runtime's manager
/// adopts it, and `bg` must look in that manager, not in the worker's.
const ROUTED: &[&str] = &["bash", "read", "write", "edit", "apply_patch", "agentgrep"];

/// Longest foreground command before a legacy worker promotes it locally.
const BACKGROUND_COMMAND_TIMEOUT_MS: u64 = super::bash::MAX_FOREGROUND_TIMEOUT_MS;
const BASH_WIRE_BUDGET: std::time::Duration = transport::WRITE_LIMIT.saturating_mul(2);
/// The clock starts before the outbound write, not when the shell starts.
/// Allow both writes plus some scheduling/settlement time. Retirement uses
/// the same maximum so it cannot truncate an accepted command's receipt.
pub(crate) const TOOL_REPLY_TIMEOUT: std::time::Duration =
    bash_reply_timeout(BACKGROUND_COMMAND_TIMEOUT_MS);
const fn bash_reply_timeout(ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(ms)
        .saturating_add(BASH_WIRE_BUDGET)
        .saturating_add(std::time::Duration::from_secs(15))
}
const OTHER_TOOL_REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(630);

/// Set in the worker process so it executes locally instead of re-routing.
static WORKER_MODE: AtomicBool = AtomicBool::new(false);

/// Sessions whose workspace lives on a client device. Their routed tools must
/// never fall back to running on the runtime host, even while the device's
/// worker is disconnected (for example right after a runtime restart, when the
/// in-memory worker registry is empty).
static REQUIRED_WORKERS: std::sync::LazyLock<StdMutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| StdMutex::new(std::collections::HashSet::new()));

/// How long a routed call waits for a required worker to reconnect before
/// failing with guidance instead of running on the wrong machine.
const REQUIRED_WORKER_RECONNECT_WAIT: std::time::Duration = std::time::Duration::from_secs(90);

/// Mark `session_id` as backed by a client-side execution worker.
pub fn require_session_worker(session_id: impl Into<String>) {
    REQUIRED_WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_id.into());
}

fn worker_required(session_id: &str) -> bool {
    REQUIRED_WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(session_id)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Frame {
    Call {
        id: u64,
        name: String,
        input: Value,
        session_id: String,
        message_id: String,
        tool_call_id: String,
        working_dir: Option<PathBuf>,
        /// Total execution limit in ms. Only the gateway may request this
        /// on a stream offering `bash.terminal.v1`, never the tool input.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bash_terminal_v1: Option<u64>,
    },
    Infer {
        id: u64,
        binding: String,
        messages: Vec<crate::message::Message>,
        tools: Vec<crate::message::ToolDefinition>,
        system: String,
        /// The worker acknowledges support by using InferCallback, never a
        /// generic event that a legacy runtime might execute without a reply.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        callback_v1: Option<inference::Mode>,
    },
    // A resume has no model input. An answer is only a previously observed
    // callback result, never an instruction to start work.
    InferResume {
        id: u64,
        through: u64,
        answer: Option<inference_jobs::Answer>,
    },
    InferAck {
        id: u64,
        through: u64,
        answer: Option<inference_jobs::Answer>,
    },
    InferPart {
        id: u64,
        seq: u64,
        part: inference_jobs::Part,
    },
    InferGone {
        id: u64,
    },
    InferCallback {
        id: u64,
        request_id: String,
        tool_name: String,
        input: Value,
    },
    InferReceipt {
        id: u64,
        request_id: String,
        content: String,
        is_error: bool,
    },
    InferEvent {
        id: u64,
        event: Box<crate::message::StreamEvent>,
        /// Token counter layout only, never an account, provider or price.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_includes_cache: Option<bool>,
    },
    InferEnd {
        id: u64,
        error: Option<String>,
    },
    Cancel {
        id: u64,
    },
    // Negotiated owner control, not a tool. Never treat an intentional
    // gateway shutdown of the registration as a recoverable I/O gap.
    DeviceRevoke,
    // Negotiated lifecycle hint only. No address, grant or operation can cross it.
    DeviceDrain {
        draining: bool,
    },
    // Stop during a transport gap addresses only the predecessor's job.
    ReceiptCancel {
        id: u64,
        session_id: String,
    },
    ProbeEnv {
        id: u64,
        working_dir: Option<PathBuf>,
        // Older probe-capable peers ignore this field and send normal EnvInfo.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        health_only: bool,
    },
    EnvInfo {
        id: u64,
        info: WorkerEnvInfo,
        // Managed stdio workers have no HTTP handshake. Only their private
        // startup probe may enable this extension on the gateway.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        status_v1: bool,
    },
    // Echoes contain no workspace data. Never time a filesystem operation
    // or a tool call as a network round trip.
    EnvPing {
        id: u64,
    },
    EnvPong {
        id: u64,
    },
    // Return the original owner Bash result. Neither frame can
    // describe or start a tool. The id is the original gateway RPC id.
    ReceiptLookup {
        id: u64,
        session_id: String,
    },
    ReceiptMiss {
        id: u64,
    },
    EnvResources {
        id: u64,
        session_id: String,
    },
    EnvResourcesInfo {
        id: u64,
        resources: resources::Resources,
    },
    RunHook {
        id: u64,
        command: String,
        stdin_json: String,
        working_dir: Option<PathBuf>,
        timeout_ms: u64,
    },
    HookResult {
        id: u64,
        outcome: RemoteHookOutcome,
    },
    OutputChunk {
        id: u64,
        stream: String,
        data: String,
    },
    Result {
        id: u64,
        output: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        metadata: Option<Value>,
        #[serde(default)]
        images: Vec<WireImage>,
        #[serde(default)]
        error: Option<String>,
    },
}

impl Frame {
    // Owner Bash produces exactly this metadata after waiting for exit.
    // Never recover a partial result, handoff or apparent success by text.
    fn completed_owner_bash(&self) -> bool {
        matches!(self, Self::Result { metadata: Some(Value::Object(m)), images, error: None, .. }
            if images.is_empty() && m.len() == 1 && m.get("exit_code").is_some_and(|v|
                v.is_null() || v.as_i64().is_some_and(|code| i32::try_from(code).is_ok())))
    }
}

#[derive(Serialize, Deserialize)]
struct WireImage {
    media_type: String,
    data: String,
    #[serde(default)]
    label: Option<String>,
}

/// The configured worker command, unless this process is itself a worker.
fn worker_command() -> Option<String> {
    if WORKER_MODE.load(Ordering::Relaxed) {
        return None;
    }
    match jcode_env::var(WORKER_ENV) {
        Ok(command) => (!command.trim().is_empty()).then_some(command),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => {
            crate::logging::warn(&format!("Invalid execution worker command: {error}"));
            None
        }
    }
}

/// Per-session worker registry. Sessions with an explicit registration get
/// their own isolated worker process and working directory; all others fall
/// back to `JCODE_EXEC_WORKER` (or run locally in-process when unset).
static SESSION_WORKERS: std::sync::LazyLock<StdMutex<HashMap<String, SessionWorkerConfig>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

/// Bind `session_id` to a dedicated execution worker command and optional working dir.
pub fn register_session_worker(
    session_id: impl Into<String>,
    command: impl Into<String>,
    working_dir: Option<PathBuf>,
) {
    let mut map = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    map.insert(
        session_id.into(),
        SessionWorkerConfig {
            command: command.into(),
            working_dir,
        },
    );
}

/// Attach a reverse-connected stream (for example, an upgraded TCP/WebSocket
/// connection from a local machine behind NAT) as the execution worker for
/// `session_id`.
pub async fn attach_session_worker_stream<R, W>(
    session_id: impl Into<String>,
    reader: R,
    writer: W,
    working_dir: Option<PathBuf>,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let _disconnected =
        attach_named_session_worker_stream(session_id, None, None, reader, writer, working_dir)
            .await;
}

/// Like [`attach_session_worker_stream`], but registers the stream as the
/// named execution environment `env_name` (for example the user's laptop
/// hostname or `jcode-cloud`). A session can hold several environments; the
/// active one receives routed tool calls and the `env` tool switches between
/// them or waits for one to come back online.
pub async fn attach_named_session_worker_stream<R, W>(
    session_id: impl Into<String>,
    env_name: Option<String>,
    client_env: Option<String>,
    reader: R,
    writer: W,
    working_dir: Option<PathBuf>,
) -> tokio::sync::oneshot::Receiver<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    attach_gateway_worker_stream(
        session_id,
        env_name,
        client_env,
        reader,
        writer,
        working_dir,
        Default::default(),
    )
    .await
}

/// Probes and extended Bash receipts require an explicit offer on this
/// exact stream. Legacy and anonymous peers opt out.
pub(crate) async fn attach_gateway_worker_stream<R, W>(
    session_id: impl Into<String>,
    env_name: Option<String>,
    client_env: Option<String>,
    reader: R,
    writer: W,
    working_dir: Option<PathBuf>,
    capabilities: jcode_serverless::gateway::WorkerCapabilities,
) -> tokio::sync::oneshot::Receiver<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let session_id = session_id.into();
    if sandbox::managed(&session_id) {
        // The Cloud scope accepts only verified broker or explicit share connections.
        return oneshot::channel().1;
    }
    let announced = env_name
        .map(|n| sanitize_env_name(&n))
        .filter(|n| !n.is_empty())
        // Keep an actual machine named sandbox addressable without letting it
        // impersonate the broker's public or internal slot.
        .map(|n| {
            if n == sandbox::NAME {
                "device:sandbox".into()
            } else {
                n
            }
        });
    let name = announced
        .clone()
        .unwrap_or_else(|| DEFAULT_ENV_NAME.to_string());
    let (client, disconnected) = spawn_client_io(reader, writer, None, announced, client_env);
    client.configure(capabilities);
    let config = SessionWorkerConfig {
        command: String::new(),
        working_dir,
    };
    let make_active = {
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let entry = envs.entry(session_id.clone()).or_default();
        entry.envs.insert(
            name.clone(),
            EnvSlot {
                config: config.clone(),
                client: Some(Arc::clone(&client)),
                connected_at: Some(std::time::SystemTime::now()),
            },
        );
        // A different machine coming online does not own a hosted turn's
        // checkout. Reconnect the same slot or wait for an explicit switch.
        let take = match entry.active.as_deref() {
            None => true,
            Some(sandbox::SLOT) => false,
            Some(active) if active == name => true,
            Some(_) if policy::scoped(&session_id) => false,
            Some(active) => !entry.envs.get(active).is_some_and(EnvSlot::online),
        };
        if take {
            entry.active = Some(name.clone());
            // Publish the selected slot and its registration atomically.
            SESSION_WORKERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_id.clone(), config);
        }
        take
    };
    if make_active && !dispatch::native(&session_id) {
        CLIENTS.lock().await.insert(session_id, client);
    }
    ENV_CHANGED.notify_waiters();
    disconnected
}

/// Name used for a worker that did not announce one.
pub const DEFAULT_ENV_NAME: &str = "worker";
/// Name of the in-runtime environment for sessions with no remote worker.
pub const LOCAL_ENV_NAME: &str = "local";

fn sanitize_env_name(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect()
}

struct EnvSlot {
    config: SessionWorkerConfig,
    client: Option<Arc<Client>>,
    connected_at: Option<std::time::SystemTime>,
}

impl EnvSlot {
    fn online(&self) -> bool {
        self.client.as_ref().is_some_and(|c| c.online())
    }
}

#[derive(Default)]
struct SessionEnvs {
    envs: std::collections::BTreeMap<String, EnvSlot>,
    active: Option<String>,
    sandbox_turn: std::sync::Weak<sandbox::Permit>,
    shared: Option<mobile_device::Selection>,
}

/// Named execution environments per session.
static SESSION_ENVS: std::sync::LazyLock<StdMutex<HashMap<String, SessionEnvs>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

const SWARM_CHILD_PREFIX: &str = "gateway-swarm:::";

// Pin the attached slot, not its current stream or the parent's mutable selection.
struct SwarmTarget {
    parent: String,
    name: String,
}

impl SessionEnvs {
    /// A shared device is a turn-local override. Keep the ordinary native
    /// preference underneath, but never use or display it as the current
    /// route while a share is selected, lost, or awaiting admission.
    fn active_slot(&self) -> Option<&str> {
        if self.shared.is_some() {
            None
        } else {
            self.active.as_deref()
        }
    }

    // A pinned slot is not permission to use a warm native sandbox once
    // the parent has lost authorization. Never follow its mutable selection.
    fn swarm_slot(&self, parent: &str, name: &str) -> Option<&EnvSlot> {
        if name == sandbox::SLOT && !sandbox::managed(parent) {
            self.sandbox_turn.upgrade()?;
        }
        self.envs
            .get(name)
            .filter(|slot| slot.config.command.is_empty() && slot.online())
    }
}

static SWARM_TARGETS: std::sync::LazyLock<StdMutex<HashMap<String, Arc<SwarmTarget>>>> =
    std::sync::LazyLock::new(|| StdMutex::new(HashMap::new()));

struct SwarmBinding(String);

impl Drop for SwarmBinding {
    fn drop(&mut self) {
        SWARM_TARGETS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
        ENV_CHANGED.notify_waiters();
    }
}

/// Keep this guard for the child's lifetime. Only a live device or authorized
/// sandbox can be inherited, never a command, another alias or the global pool.
pub(crate) fn bind_swarm_child(
    parent: &str,
    child: &str,
) -> anyhow::Result<impl Send + Sync + use<>> {
    anyhow::ensure!(
        child
            .strip_prefix(SWARM_CHILD_PREFIX)
            .is_some_and(|id| { id.len() == 36 && uuid::Uuid::parse_str(id).is_ok() }),
        "expected gateway-swarm:::<uuid> child id"
    );
    anyhow::ensure!(
        !parent.is_empty() && parent != GLOBAL_POOL_KEY && !parent.starts_with(SWARM_CHILD_PREFIX),
        "invalid swarm parent"
    );
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let name = envs
        .get(parent)
        .and_then(|entry| {
            let name = entry.active_slot()?;
            entry.swarm_slot(parent, name).map(|_| name)
        })
        .context(
            if sandbox::managed(parent)
                || envs
                    .get(parent)
                    .is_some_and(|entry| entry.active.as_deref() == Some(sandbox::SLOT))
            {
                sandbox::NO_ENV
            } else {
                "swarm parent has no live attached worker"
            },
        )?;
    let workers = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(
        name == sandbox::SLOT
            || workers
                .get(parent)
                .is_some_and(|cfg| cfg.command.is_empty()),
        "swarm parent is not using an attached worker"
    );
    let mut targets = SWARM_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(!targets.contains_key(child), "swarm child already bound");
    targets.insert(
        child.to_owned(),
        Arc::new(SwarmTarget {
            parent: parent.to_owned(),
            name: name.to_owned(),
        }),
    );
    let activity = jcode_serverless::gateway::EnvironmentActivity::worker_lifetime(parent);
    Ok((SwarmBinding(child.to_owned()), activity))
}

fn swarm_target(child: &str) -> Result<Arc<SwarmTarget>> {
    SWARM_TARGETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(child)
        .cloned()
        .context("swarm child has no attached worker binding")
}

fn swarm_worker(target: &SwarmTarget) -> Option<(Arc<Client>, Option<PathBuf>)> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = envs
        .get(&target.parent)?
        .swarm_slot(&target.parent, &target.name)?;
    Some((slot.client.clone()?, slot.config.working_dir.clone()))
}

async fn swarm_client(child: &str) -> Result<(Arc<SwarmTarget>, Arc<Client>, Option<PathBuf>)> {
    let target = swarm_target(child)?;
    let deadline = tokio::time::Instant::now() + REQUIRED_WORKER_RECONNECT_WAIT;
    loop {
        let notified = ENV_CHANGED.notified();
        let worker = swarm_worker(&target);
        // A waiting call must not follow a later binding of the same id.
        anyhow::ensure!(
            Arc::ptr_eq(&target, &swarm_target(child)?),
            "swarm child binding changed"
        );
        if let Some((client, cwd)) = worker {
            return Ok((target, client, cwd));
        }
        anyhow::ensure!(
            target.name != sandbox::SLOT,
            "Sandbox is offline. Ask the coordinator to use the env tool with action=sandbox."
        );
        tokio::time::timeout_at(deadline, notified)
            .await
            .context("swarm parent's attached worker is offline")?;
    }
}

/// Fired whenever any execution environment connects, disconnects or the
/// active environment changes. `env wait` parks on this, so waiting for an
/// environment costs no model tokens.
static ENV_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Update display-only transport liveness without selecting or visiting a slot.
pub(crate) fn refresh_activity(session: &str) {
    use jcode_serverless::gateway::EnvironmentActivity;
    if sandbox::managed(session) {
        // Direct chats have account- and chat-scoped presence, not native slots.
        return EnvironmentActivity::refresh(session);
    }
    let live = {
        let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        envs.get(session)
            .into_iter()
            .flat_map(|entry| entry.envs.values())
            .filter(|slot| slot.online())
            .filter_map(|slot| {
                let client = slot.client.as_ref()?;
                Some((client.activity_target()?, Arc::downgrade(&client.alive)))
            })
            .collect()
    };
    EnvironmentActivity::refresh_native(session, &live);
}

#[path = "remote_exec/environments.rs"]
mod environments;
pub use environments::{EnvStatus, EnvWaitOutcome, list_envs, switch_env, wait_for_env};
mod resources;
mod status;
pub(crate) use status::environment_status;

/// Short guidance appended to disconnect errors so the agent can pick a
/// sensible next step instead of retrying blindly.
fn env_hint(session_id: &str) -> String {
    if mobile_device::routed(session_id) {
        return " Verify the previous outcome before retrying. Use env action=list to check the current device or sandbox.".into();
    }
    if sandbox::selected(session_id) {
        return " Use the env tool with action=sandbox to reconnect. Verify the previous outcome before retrying.".into();
    }
    let envs = list_envs(session_id);
    if envs.is_empty() {
        return String::new();
    }
    let others: Vec<String> = envs
        .iter()
        .filter(|e| !e.active)
        .map(|e| {
            format!(
                "{} ({})",
                e.name,
                if e.online { "online" } else { "offline" }
            )
        })
        .collect();
    let mut hint = String::from(
        " The execution environment is offline. Use the `env` tool: action=wait blocks (no tokens used) until it reconnects",
    );
    if others.is_empty() {
        hint.push('.');
    } else {
        hint.push_str(&format!(
            ", or action=switch to another environment: {}.",
            others.join(", ")
        ));
    }
    hint.push_str(" A command that was in flight may or may not have completed.");
    hint
}

/// Remove a session's worker registration and tear down its live worker if any.
pub async fn unregister_session_worker(session_id: &str) {
    {
        let mut envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
        envs.remove(session_id);
        map.remove(session_id);
    }
    ENV_CHANGED.notify_waiters();
    let mut pool = CLIENTS.lock().await;
    pool.remove(session_id);
}

pub(crate) mod mobile_device;
mod policy;
pub(crate) mod sandbox;
pub(crate) use policy::scoped as reserved_worker_scope;

mod dispatch;
mod legacy_bash;
use dispatch::{Target, session_worker_config};

/// Whether this tool call should leave the runtime for `session_id`.
pub(crate) fn routes(tool: &str, session_id: &str) -> bool {
    ROUTED.contains(&tool) && has_remote_worker(session_id)
}

/// Whether `session_id` is backed by a remote execution worker (used to route
/// shell hooks and probe the remote environment).
pub fn has_remote_worker(session_id: &str) -> bool {
    // Reserve the namespace even before binding and after guard teardown.
    session_id.starts_with(SWARM_CHILD_PREFIX)
        || !matches!(session_worker_config(session_id), Target::Local)
}

mod transport;
use transport::{Client, spawn_client_io};
mod inference;
mod inference_jobs;
mod inference_reader;
pub(crate) use inference::{Callbacks, infer};
pub(crate) use inference_jobs::InferenceJobs;
mod video;
pub(crate) use video::RemoteVideoReader;
mod speech;
pub(crate) use speech::register_speech;

/// Model context and attachments belong to the submitting reverse worker.
/// Never follow the active workspace, a swarm alias or a command worker.
fn submitting_worker(session_id: &str, client_env: &str) -> Result<Option<Arc<Client>>> {
    let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
    Ok(submitting_slot(envs.get(session_id), client_env)?.map(|(_, client)| client.clone()))
}

fn submitting_slot<'a>(
    entry: Option<&'a SessionEnvs>,
    client_env: &str,
) -> Result<Option<(&'a str, &'a Arc<Client>)>> {
    let Some(entry) = entry else { return Ok(None) };
    let mut matching = entry.envs.iter().filter_map(|(name, slot)| {
        let client = slot.client.as_ref()?;
        (slot.config.command.is_empty()
            && client.client_env.as_deref() == Some(client_env)
            && client.online())
        .then_some((name.as_str(), client))
    });
    let worker = matching.next();
    anyhow::ensure!(matching.next().is_none(), "ambiguous submitting worker");
    Ok(worker)
}

const GLOBAL_POOL_KEY: &str = "__default__";
static CLIENTS: std::sync::LazyLock<tokio::sync::Mutex<HashMap<String, Arc<Client>>>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Observe the live dedicated client in the dispatch pool, without starting a
/// worker or turning an anonymous slot's display label into a machine name.
pub(crate) async fn selected_worker_usage(
    session_id: &str,
    submitting_env: Option<&str>,
) -> (Option<String>, Option<bool>) {
    let private = mobile_device::routed(session_id);
    let client = if private {
        mobile_device::current(session_id)
            .ok()
            .map(|(client, _)| client)
    } else if dispatch::native(session_id) {
        dispatch::native_client(session_id)
            .ok()
            .map(|(client, _)| client)
    } else if session_id.starts_with(SWARM_CHILD_PREFIX) {
        match swarm_target(session_id) {
            Ok(target) => swarm_worker(&target),
            Err(error) => {
                crate::logging::debug(&format!("Swarm usage unavailable: {error}"));
                None
            }
        }
        .map(|(client, _)| client)
    } else {
        CLIENTS
            .lock()
            .await
            .get(session_id)
            .filter(|c| c.alive.load(Ordering::Relaxed) && !c.frames.is_closed())
            .cloned()
    };
    let Some(client) = client else {
        return (None, None);
    };
    // Even if a native worker and a share announce identical hostnames, a
    // share can never be the submitting worker for callbacks or handoff.
    if private && dispatch::native(session_id) {
        return (client.announced_name.clone(), Some(false));
    }
    let local = submitting_env
        .filter(|id| !id.is_empty())
        .zip(client.client_env.as_deref().filter(|id| !id.is_empty()))
        .map(|(origin, selected)| origin == selected);
    (client.announced_name.clone(), local)
}

/// Prefer the environment selected when the turn finished, but fall back to
/// the one selected at turn start if the device detached mid-turn. Locality is
/// only borrowed from the start snapshot when it names the same environment.
pub(crate) fn merge_worker_usage(
    started: (Option<String>, Option<bool>),
    finished: (Option<String>, Option<bool>),
) -> (Option<String>, Option<bool>) {
    match finished {
        (None, _) => started,
        (Some(name), None) if started.0.as_deref() == Some(name.as_str()) => {
            (Some(name), started.1)
        }
        other => other,
    }
}

async fn client_for(session_id: &str) -> Result<(Arc<Client>, Option<PathBuf>)> {
    if dispatch::native(session_id) {
        // A known offline slot should return a definite not-run result now.
        // Waiting or switching is a separate, explicit decision by the agent.
        return dispatch::native_client(session_id);
    }
    if sandbox::selected(session_id) {
        return sandbox::client(session_id).context(sandbox::NO_ENV);
    }
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        let (_, client, cwd) = swarm_client(session_id).await?;
        return Ok((client, cwd));
    }
    match client_for_once(session_id).await {
        Err(error) if worker_required(session_id) => {
            // The device is offline. Wait (no tokens) for it to reattach,
            // then retry once; never run on the runtime host instead.
            match wait_for_env(session_id, None, REQUIRED_WORKER_RECONNECT_WAIT).await {
                EnvWaitOutcome::Online(_) => client_for_once(session_id).await,
                EnvWaitOutcome::TimedOut => Err(error.context(
                    "the execution environment for this session is offline, so the call was not run. \
                     Use the `env` tool with action=wait to block until it reconnects.",
                )),
            }
        }
        other => other,
    }
}

async fn client_for_once(session_id: &str) -> Result<(Arc<Client>, Option<PathBuf>)> {
    if dispatch::native(session_id) {
        return dispatch::native_client(session_id);
    }
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        let target = swarm_target(session_id)?;
        return swarm_worker(&target).context("swarm worker is offline");
    }
    let (pool_key, config) = match session_worker_config(session_id) {
        Target::Local => anyhow::bail!("no execution worker is configured for session"),
        Target::Offline => anyhow::bail!(
            "attached execution worker for session `{session_id}` disconnected.{}",
            env_hint(session_id)
        ),
        Target::Pool(key, config) => (key, config),
    };
    let mut pool = CLIENTS.lock().await;
    if let Some(client) = pool.get(pool_key)
        && !client.frames.is_closed()
        && client.alive.load(Ordering::Relaxed)
    {
        return Ok((Arc::clone(client), config.working_dir));
    }
    let command = config.command;
    if command.trim().is_empty() {
        anyhow::bail!(
            "attached execution worker for session `{session_id}` disconnected.{}",
            env_hint(session_id)
        );
    }
    let mut child = jcode_env::tokio_command("sh")
        .arg("-c")
        .arg(&command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("could not start execution worker `{command}`"))?;
    let stdin = child.stdin.take().context("worker has no stdin")?;
    let stdout = child.stdout.take().context("worker has no stdout")?;
    let (client, _) = spawn_client_io(stdout, stdin, Some(child), None, None);
    pool.insert(pool_key.to_owned(), Arc::clone(&client));
    Ok((client, config.working_dir))
}

tokio::task_local! {
    pub(crate) static LIVE_BASH_HANDOFF: std::cell::Cell<Option<LiveBashHandoff>>;
}

// The user action must not make a task that the turn is forbidden to access.
fn manual_handoff(registry: &Registry, session: &str) -> Option<LiveBashHandoff> {
    let handoff = LIVE_BASH_HANDOFF.try_with(std::cell::Cell::take).ok()??;
    (registry.turn_allows("bg")
        && registry
            .tools
            .try_read()
            .is_ok_and(|tools| tools.contains_key("bg"))
        && registry.mcp_identity_for_alias("bg").is_none()
        && !crate::tool::sdk::custom(session, "bg")
        && crate::tool::creation_allows(session, "bg")
        && registry.check_builtin_policy(session, "bg").is_ok())
    .then_some(handoff)
}

// Protocol tests without a registry have no authority to read device files.
#[cfg(test)]
pub(crate) async fn execute(name: &str, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
    execute_registered(&Registry::empty(), name, input, ctx).await
}

/// Run one routed tool call in the execution environment.
pub(super) async fn execute_registered(
    registry: &Registry,
    name: &str,
    input: Value,
    ctx: &ToolContext,
) -> Result<ToolOutput> {
    let start_by = if name == "bash" {
        // Never make malformed input executable by overwriting its timeout.
        let requested = input.get("timeout").filter(|t| !t.is_null());
        anyhow::ensure!(requested.is_none_or(Value::is_u64), "invalid Bash timeout");
        let background = input.get("run_in_background").filter(|v| !v.is_null());
        anyhow::ensure!(
            background.is_none_or(Value::is_boolean),
            "invalid Bash background flag"
        );
        if background.and_then(Value::as_bool) == Some(true) {
            return execute_background(registry, input, ctx, None, None, None).await;
        }
        let timeout_ms = super::bash::foreground_timeout_ms(requested.and_then(Value::as_u64));
        // Both frame writes are outside the worker's own foreground timer.
        let start_by = super::codemode::bash_start_deadline(
            std::time::Duration::from_millis(timeout_ms) + BASH_WIRE_BUDGET,
        )?;
        // A script's admission deadline still applies, but the gateway can
        // own its receipt after the soft wait. Shared devices have hard stops.
        if reserved_worker_scope(&ctx.session_id) && input.is_object() {
            let handoff = manual_handoff(registry, &ctx.session_id);
            if !mobile_device::routed(&ctx.session_id) || handoff.is_some() {
                return execute_background(
                    registry,
                    input,
                    ctx,
                    Some(timeout_ms),
                    start_by,
                    handoff,
                )
                .await;
            }
        }
        start_by
    } else {
        None
    };
    call(name, input, ctx, start_by).await
}

fn worker_foreground(input: &mut Value) {
    if let Some(fields) = input.as_object_mut() {
        fields.insert("run_in_background".into(), Value::Bool(false));
        fields.insert("timeout".into(), BACKGROUND_COMMAND_TIMEOUT_MS.into());
    }
}

/// Keep Bash in the foreground on the worker. Only the gateway can hand its
/// receipt to a task that this session can actually inspect, wait on or cancel.
async fn execute_background(
    registry: &Registry,
    mut input: Value,
    ctx: &ToolContext,
    foreground_ms: Option<u64>,
    start_by: Option<tokio::time::Instant>,
    handoff: Option<LiveBashHandoff>,
) -> Result<ToolOutput> {
    let flag =
        |key: &str, default: bool| input.get(key).and_then(Value::as_bool).unwrap_or(default);
    let wake = flag("wake", false);
    let notify = flag("notify", true) || wake;
    let text = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let display_name =
        crate::util::truncate_str(text("intent").or(text("command")).unwrap_or("bash"), 28)
            .to_string();
    // A foreground timeout is a soft wait. An explicit background timeout
    // is a runtime limit. Only a worker offering terminal receipts can use
    // the latter without silently handing the job to its own manager.
    let managed = mobile_device::routed(&ctx.session_id);
    let terminal_ms = (!managed).then(|| {
        let max = super::bash::MAX_TERMINAL_TIMEOUT_MS;
        match foreground_ms {
            Some(_) => max,
            None => input
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(max)
                .clamp(1, max),
        }
    });
    // Keep the original hard limit until the accepting socket can check it.
    let scoped = reserved_worker_scope(&ctx.session_id);
    // For a managed foreground call the original timeout is a hard stop.
    // A swipe can move the waiter, never rewrite or extend that deadline.
    if !scoped || (managed && foreground_ms.is_none()) {
        worker_foreground(&mut input);
    }
    let mut legacy = false;
    let mut user_ack = None;
    let handle = if scoped {
        let watch = legacy_bash::Watch::permitted(registry, &ctx.session_id);
        // Never report a background task, or let it follow a later binding,
        // if there was no worker when the model actually requested Bash.
        let request = admit(
            submit_with_budget("bash", input, ctx, terminal_ms),
            start_by,
        )
        .await?;
        legacy = terminal_ms.is_some() && request.terminal_ms.is_none();
        let mut watch = watch.filter(|_| legacy);
        let full_wait = legacy && foreground_ms == Some(BACKGROUND_COMMAND_TIMEOUT_MS);
        let running = if full_wait {
            // Preserve the wire reserve. At the legacy maximum only promote
            // automatically when the device confirms it still owns live work.
            watch.as_mut().map(legacy_bash::Watch::on_running)
        } else {
            None
        };
        let session = ctx.session_id.clone();
        // Keep ownership until the foreground budget expires. Moving this
        // *same* future preserves both the issuing socket and the original
        // reply deadline. Dropping it before adoption still sends Cancel.
        let mut receipt = Box::pin(async move { receive_watched(request, &session, watch).await });
        if let Some(ms) = foreground_ms {
            tokio::select! {
                biased;
                result = &mut receipt => return result,
                Some(ack) = async { handoff?.requested(&ctx.session_id, &ctx.tool_call_id).await } => user_ack = Some(ack),
                Some(()) = async { running?.await.ok() } => {},
                _ = tokio::time::sleep(std::time::Duration::from_millis(ms)), if !managed && !full_wait => {},
            }
        }
        tokio::spawn(receipt)
    } else {
        let task_ctx = ctx.clone();
        tokio::spawn(async move { call("bash", input, &task_ctx, None).await })
    };
    let info = crate::background::global()
        .adopt_with_options(
            "bash",
            Some(display_name.clone()),
            &ctx.session_id,
            notify,
            wake,
            handle,
        )
        .await;
    let manual = user_ack.is_some();
    if let Some(ack) = user_ack {
        // A dropped HTTP response must not cancel or reissue the adopted call.
        let _ = ack.send(());
    }
    if start_by.is_some() {
        // Report the trusted manager ID, not text supplied by JS or a worker.
        super::codemode::record_bash_handoff(&info.task_id);
    }
    let delivery = if wake {
        "The agent will be woken when the task completes."
    } else if notify {
        "You will be notified when the task completes."
    } else {
        "Notifications disabled."
    };
    let reason = match foreground_ms {
        Some(_) if manual => "Command moved to background by the user. Wait for the original command's result using this task ID; do not rerun it.".into(),
        Some(ms) => format!(
            "Foreground wait ended after {ms}ms. The original command's result is pending in background. Wait for this task; do not rerun the command."
        ),
        None if legacy => format!(
            "Command started in background as requested. This worker may lose the final result after {BACKGROUND_COMMAND_TIMEOUT_MS} ms. Wait for this task and do not rerun the command. For longer jobs, update and reconnect the worker first."
        ),
        None => "Command started in background as requested.".into(),
    };
    Ok(ToolOutput::new(format!(
        "{reason}\n\nTask ID: {}\nName: {display_name}\n\n{delivery}\n\n{}",
        info.task_id,
        super::BACKGROUND_WAIT_GUIDANCE
    ))
    .with_metadata(serde_json::json!({
        "background": true,
        "task_id": info.task_id,
        "display_name": display_name,
        "timeout_promoted": foreground_ms.is_some() && !manual,
        "user_promoted": manual,
        "foreground_timeout_ms": foreground_ms,
    })))
}

async fn call(
    name: &str,
    input: Value,
    ctx: &ToolContext,
    start_by: Option<tokio::time::Instant>,
) -> Result<ToolOutput> {
    let request = admit(submit_call(name, input, ctx), start_by).await?;
    receive_call(request, &ctx.session_id).await
}

// Admission can await a probe or reconnect. There is no await after enqueue
// in submit_with_budget. Never race an already submitted call's receipt.
async fn admit(
    submit: impl Future<Output = Result<transport::Request>>,
    start_by: Option<tokio::time::Instant>,
) -> Result<transport::Request> {
    let Some(deadline) = start_by else {
        return submit.await;
    };
    tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => anyhow::bail!(super::codemode::BASH_NOT_RUN),
        result = submit => result,
    }
}

async fn submit_call(name: &str, input: Value, ctx: &ToolContext) -> Result<transport::Request> {
    submit_with_budget(name, input, ctx, None).await
}

async fn submit_with_budget(
    name: &str,
    input: Value,
    ctx: &ToolContext,
    bash_terminal_v1: Option<u64>,
) -> Result<transport::Request> {
    let call = |configured_dir: Option<PathBuf>| Frame::Call {
        bash_terminal_v1,
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        name: name.into(),
        input,
        session_id: ctx.session_id.clone(),
        message_id: ctx.message_id.clone(),
        tool_call_id: ctx.tool_call_id.clone(),
        working_dir: configured_dir.or_else(|| ctx.working_dir.clone()),
    };
    let (client, mut request) = if mobile_device::routed(&ctx.session_id) {
        anyhow::ensure!(ROUTED.contains(&name), "unsupported Cloud workspace tool");
        mobile_device::submit(&ctx.session_id, call)?
    } else if dispatch::native(&ctx.session_id) {
        dispatch::submit_native(&ctx.session_id, call).await?
    } else if ctx.session_id.starts_with(SWARM_CHILD_PREFIX) {
        dispatch::submit_swarm(&ctx.session_id, call).await?
    } else {
        let (client, configured_dir) = client_for(&ctx.session_id).await?;
        let request = client.submit(call(configured_dir))?;
        (client, request)
    };
    request.activity = client.observe(&ctx.session_id, true);
    Ok(request)
}

async fn receive_call(request: transport::Request, session_id: &str) -> Result<ToolOutput> {
    receive_watched(request, session_id, None).await
}

async fn receive_watched(
    mut request: transport::Request,
    session_id: &str,
    watch: Option<legacy_bash::Watch>,
) -> Result<ToolOutput> {
    // A submitted call may already have changed the workspace. Neither a
    // disconnect nor a late reply authorizes the next inference to repeat it.
    let limit = if request.bash {
        request
            .terminal_ms
            .map_or(TOOL_REPLY_TIMEOUT, bash_reply_timeout)
    } else {
        OTHER_TOOL_REPLY_TIMEOUT
    };
    let frame = request.recv_tool(limit).await.map_err(|err| {
        let hint = if policy::scoped(session_id) {
            " A dispatched tool may have run. Do not replay it.".to_owned()
        } else {
            env_hint(session_id)
        };
        anyhow::Error::new(UnknownToolOutcome::new(format!("{err}.{hint}")))
    })?;
    let Frame::Result {
        output,
        title,
        metadata,
        images,
        error,
        ..
    } = frame
    else {
        return Err(UnknownToolOutcome::new("wrong tool result kind").into());
    };
    let receipt = ToolOutput {
        output,
        title,
        metadata,
        images: images
            .into_iter()
            .map(|image| ToolImage {
                media_type: image.media_type,
                data: image.data,
                label: image.label,
            })
            .collect(),
    };
    // Check for device handoffs before returning any errors or partial results.
    // Even a worker that promised terminal receipts could send a private task
    // ID, paths and wait instructions instead of actual command output.
    if request.bash
        && receipt
            .metadata
            .as_ref()
            .is_some_and(|m| m["timeout_promoted"] == true)
    {
        if error.is_none()
            && request.terminal_ms.is_none()
            && let Some(watch) = watch
            && let Some(result) = watch.finish(&request, session_id, &receipt).await
        {
            return Ok(result);
        }
        return Err(UnknownToolOutcome::new(
            "Bash continued on the execution device after its timeout. No final receipt reached this runtime. Check the original device and do not rerun the command.",
        ).into());
    }
    // Older Alt+B acknowledgements have no metadata or title, unlike Bash
    // output (always titled). Never interpret arbitrary command stdout as
    // an exit code or a completed handoff.
    if request.bash
        && (receipt.metadata.as_ref().is_some_and(|m| {
            m["background"] == true
                || ["task_id", "status_file", "output_file"]
                    .iter()
                    .any(|k| m.get(*k).is_some())
        }) || (receipt.title.is_none()
            && receipt.metadata.is_none()
            && receipt
                .output
                .starts_with("Tool 'bash' was moved to background by user request (task_id: ")))
    {
        return Err(UnknownToolOutcome::new(
            "Bash moved to background on the execution device without a final receipt. Check the original device and do not rerun the command.",
        ).into());
    }
    if let Some(error) = error {
        return Err(anyhow::Error::msg(error));
    }
    if let Some(ms) = request.terminal_ms {
        // A negotiated successful RPC must provide a terminal receipt. Never
        // infer a zero exit from text or an empty legacy reply.
        let valid = receipt.metadata.as_ref().is_some_and(|m| {
            let code = m.get("exit_code");
            m["bash_outcome_unknown"] != true
                && match m.get("timed_out") {
                    Some(Value::Bool(true)) => m["timeout_ms"] == ms && code == Some(&Value::Null),
                    Some(Value::Bool(false)) | None => code.is_some_and(|c| {
                        c.is_null() || c.as_i64().is_some_and(|n| i32::try_from(n).is_ok())
                    }),
                    _ => false,
                }
        });
        if !valid {
            return Err(UnknownToolOutcome::new(
                "Bash did not return a confirmed terminal receipt. Check for partial effects on the original device and do not rerun the command.",
            ).with_partial(receipt).into());
        }
    }
    Ok(receipt)
}

// Keep the original public path for runtime and TUI callers.
pub use jcode_tool_types::UnknownToolOutcome;

/// Probe the remote execution environment's OS, arch, hostname, cwd, and git branch.
pub async fn probe_env(session_id: &str, working_dir: Option<PathBuf>) -> Result<WorkerEnvInfo> {
    let (client, configured_dir) = client_for(session_id).await?;
    let mut request = client.submit(Frame::ProbeEnv {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        working_dir: configured_dir.or(working_dir),
        health_only: false,
    })?;
    let Frame::EnvInfo { info, .. } = request.recv(std::time::Duration::from_secs(15)).await?
    else {
        anyhow::bail!("wrong worker environment response");
    };
    Ok(info)
}

/// Keep hooks in the execution environment. Bound both process execution and
/// delivery so an older worker that silently ignores the request cannot hang.
pub async fn run_hook(
    session_id: &str,
    command: &str,
    stdin_json: &str,
    working_dir: Option<PathBuf>,
    timeout_ms: u64,
) -> Result<RemoteHookOutcome> {
    let (client, configured_dir) = client_for(session_id).await?;
    let timeout_ms = timeout_ms.clamp(100, BACKGROUND_COMMAND_TIMEOUT_MS);
    let mut request = client.submit(Frame::RunHook {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        command: command.into(),
        stdin_json: stdin_json.into(),
        working_dir: configured_dir.or(working_dir),
        timeout_ms,
    })?;
    let limit = std::time::Duration::from_millis(timeout_ms + 5_000);
    let Frame::HookResult { outcome, .. } = request
        .recv(limit)
        .await
        .context("remote hook outcome unknown")?
    else {
        anyhow::bail!("wrong worker hook response");
    };
    Ok(outcome)
}

struct NoModel;
#[async_trait::async_trait]
impl crate::provider::Provider for NoModel {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[jcode_message_types::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        anyhow::bail!("the execution worker never calls a model")
    }
    fn name(&self) -> &str {
        "exec-worker"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(NoModel)
    }
}

#[path = "remote_exec/worker.rs"]
mod worker;
mod worker_callbacks;
#[cfg(unix)]
pub(super) use worker::RequestGroup;
#[cfg(target_os = "linux")]
pub use worker::laptop;
#[cfg(test)]
use worker::*;
#[cfg(test)]
pub(crate) use worker::{TestOwner, serve_test_share};
pub(crate) use worker::{WorkerLifecycle, connect_worker_to_gateway_controlled};
pub use worker::{
    connect_worker_to_gateway, connect_worker_to_gateway_ready, run_worker, run_worker_stdio,
    share_mobile_device,
};

impl Registry {
    /// Execute a tool in this process with no hooks, policy, telemetry or
    /// context guard. The runtime applies all of those around the remote call.
    async fn execute_local(
        &self,
        name: &str,
        input: Value,
        ctx: ToolContext,
    ) -> Result<ToolOutput> {
        let tool: Arc<dyn Tool> = self
            .tools
            .read()
            .await
            .get(name)
            .cloned()
            .with_context(|| format!("unknown tool `{name}`"))?;
        tool.execute(input, ctx).await
    }
}

#[cfg(test)]
mod delivery_tests;
#[cfg(test)]
#[path = "remote_exec/tests.rs"]
mod tests;

#[cfg(test)]
mod swarm_binding_tests {
    use super::*;

    fn child_id() -> String {
        format!("gateway-swarm:::{}", uuid::Uuid::new_v4())
    }

    async fn attach(
        parent: &str,
        name: &str,
        dir: &str,
    ) -> (tokio::io::DuplexStream, oneshot::Receiver<()>) {
        let (stream, peer) = tokio::io::duplex(256);
        let (reader, writer) = tokio::io::split(stream);
        let disconnected = attach_named_session_worker_stream(
            parent,
            Some(name.into()),
            None,
            reader,
            writer,
            Some(dir.into()),
        )
        .await;
        (peer, disconnected)
    }

    #[tokio::test]
    async fn reserved_children_require_a_live_attached_parent() {
        let parent = "tenant-sw-test::command";
        let child = child_id();
        assert!(routes("bash", &child));
        assert!(has_remote_worker(&child));
        assert!(client_for(&child).await.is_err());
        assert!(bind_swarm_child(parent, &child).is_err());
        register_session_worker(parent, "false", None);
        assert!(bind_swarm_child(parent, &child).is_err());
        let _peer = attach(parent, "device", "/workspace").await;
        for invalid in [parent, "gateway-swarm:::bad", "tenant::gateway-swarm:::bad"] {
            assert!(bind_swarm_child(parent, invalid).is_err());
        }
        let guard = bind_swarm_child(parent, &child).unwrap();
        assert!(bind_swarm_child(parent, &child).is_err());
        assert!(bind_swarm_child(&child, &child_id()).is_err());
        drop(guard);
        assert!(routes("read", &child));
        assert!(client_for(&child).await.is_err());
        assert!(client_for(parent).await.is_ok());
        unregister_session_worker(parent).await;
    }

    #[tokio::test]
    async fn child_follows_only_the_bound_slot_across_reconnect() {
        let parent = "tenant-sw-a::shared";
        let other = "tenant-sw-b::shared";
        let child = child_id();
        let (peer, disconnected) = attach(parent, "device", "/first").await;
        let _other = attach(other, "device", "/other").await;
        let guard = bind_swarm_child(parent, &child).unwrap();
        let (original, _) = client_for(parent).await.unwrap();
        let _second = attach(parent, "second", "/second").await;
        switch_env(parent, "second").await.unwrap();
        let (selected, dir) = client_for(&child).await.unwrap();
        assert!(Arc::ptr_eq(&original, &selected));
        assert_eq!(dir, Some(PathBuf::from("/first")));
        drop(peer);
        let _ = disconnected.await;
        let waiting = client_for(&child);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        let (replacement, disconnected) = attach(parent, "device", "/new").await;
        let (selected, dir) = tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(dir, Some(PathBuf::from("/new")));
        assert!(!Arc::ptr_eq(&original, &selected));
        assert_eq!(
            selected_worker_usage(&child, None).await.0.as_deref(),
            Some("device")
        );
        drop(replacement);
        let _ = disconnected.await;
        let waiting = client_for(&child);
        tokio::pin!(waiting);
        assert!(futures::poll!(&mut waiting).is_pending());
        drop(guard);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
                .await
                .unwrap()
                .is_err()
        );
        unregister_session_worker(parent).await;
        unregister_session_worker(other).await;
    }
}
