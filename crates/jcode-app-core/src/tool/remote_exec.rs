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
//! Prototype limits, see `docs/SERVERLESS.md`: no interactive stdin
//! forwarding, one worker per runtime process rather than per session, and a
//! command that runs past ten minutes is promoted inside the worker.
use super::{Registry, Tool, ToolContext, ToolExecutionMode, ToolImage, ToolOutput};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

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

/// Longest foreground command the worker runs before `bash` promotes it into
/// the worker's own background manager, where the runtime cannot follow.
const BACKGROUND_COMMAND_TIMEOUT_MS: u64 = 600_000;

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
    },
    Infer {
        id: u64,
        binding: String,
        messages: Vec<crate::message::Message>,
        tools: Vec<crate::message::ToolDefinition>,
        system: String,
    },
    InferEvent {
        id: u64,
        event: Box<crate::message::StreamEvent>,
    },
    InferEnd {
        id: u64,
        error: Option<String>,
    },
    Cancel {
        id: u64,
    },
    ProbeEnv {
        id: u64,
        working_dir: Option<PathBuf>,
    },
    EnvInfo {
        id: u64,
        info: WorkerEnvInfo,
    },
    RunHook {
        id: u64,
        command: String,
        #[serde(default)]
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
        #[serde(default)]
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
    let session_id = session_id.into();
    let announced = env_name
        .map(|n| sanitize_env_name(&n))
        .filter(|n| !n.is_empty());
    let name = announced
        .clone()
        .unwrap_or_else(|| DEFAULT_ENV_NAME.to_string());
    let (client, disconnected) = spawn_client_io(reader, writer, None, announced, client_env);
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
        // Become active when nothing is active, when this is the active env
        // reconnecting, or when the active env is offline (failover only
        // happens to an environment that is actually reachable).
        let take = match entry.active.as_deref() {
            None => true,
            Some(active) if active == name => true,
            Some(active) => !entry.envs.get(active).is_some_and(EnvSlot::online),
        };
        if take {
            entry.active = Some(name.clone());
        }
        take
    };
    if make_active {
        {
            let mut map = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(session_id.clone(), config);
        }
        let mut pool = CLIENTS.lock().await;
        pool.insert(session_id, client);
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
        self.client
            .as_ref()
            .is_some_and(|c| c.alive.load(Ordering::Relaxed) && !c.frames.is_closed())
    }
}

#[derive(Default)]
struct SessionEnvs {
    envs: std::collections::BTreeMap<String, EnvSlot>,
    active: Option<String>,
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

/// Keep this guard for the child's lifetime. Only a live reverse-connected
/// worker can be inherited, never a command, another alias or the global pool.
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
            let name = entry.active.as_ref()?;
            entry.envs.get(name)?.online().then_some(name)
        })
        .context("swarm parent has no live attached worker")?;
    let workers = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(
        workers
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
            name: name.clone(),
        }),
    );
    Ok(SwarmBinding(child.to_owned()))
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
    let slot = envs.get(&target.parent)?.envs.get(&target.name)?;
    if !slot.online() {
        return None;
    }
    Some((slot.client.clone()?, slot.config.working_dir.clone()))
}

async fn swarm_client(child: &str) -> Result<(Arc<Client>, Option<PathBuf>)> {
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
        if let Some(worker) = worker {
            return Ok(worker);
        }
        tokio::time::timeout_at(deadline, notified)
            .await
            .context("swarm parent's attached worker is offline")?;
    }
}

/// Fired whenever any execution environment connects, disconnects or the
/// active environment changes. `env wait` parks on this, so waiting for an
/// environment costs no model tokens.
static ENV_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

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
        !session_id.starts_with(SWARM_CHILD_PREFIX),
        "swarm children are pinned to their parent's attached worker"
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

/// Short guidance appended to disconnect errors so the agent can pick a
/// sensible next step instead of retrying blindly.
fn env_hint(session_id: &str) -> String {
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
    SESSION_ENVS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
    ENV_CHANGED.notify_waiters();
    {
        let mut map = SESSION_WORKERS.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(session_id);
    }
    let mut pool = CLIENTS.lock().await;
    pool.remove(session_id);
}

fn session_worker_config(session_id: &str) -> Option<SessionWorkerConfig> {
    if WORKER_MODE.load(Ordering::Relaxed) {
        return None;
    }
    if let Some(cfg) = SESSION_WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
    {
        return Some(cfg);
    }
    if worker_required(session_id) {
        // Routed, but with no command: `client_for` waits for the device to
        // reattach instead of executing on the runtime host.
        return Some(SessionWorkerConfig {
            command: String::new(),
            working_dir: None,
        });
    }
    worker_command().map(|command| SessionWorkerConfig {
        command,
        working_dir: jcode_env::var_os(WORKDIR_ENV).map(PathBuf::from),
    })
}

/// Whether this tool call should leave the runtime for `session_id`.
pub(crate) fn routes(tool: &str, session_id: &str) -> bool {
    ROUTED.contains(&tool) && has_remote_worker(session_id)
}

/// Whether `session_id` is backed by a remote execution worker (used to route
/// shell hooks and probe the remote environment).
pub fn has_remote_worker(session_id: &str) -> bool {
    // Reserve the namespace even before binding and after guard teardown.
    session_id.starts_with(SWARM_CHILD_PREFIX) || session_worker_config(session_id).is_some()
}

type Pending = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<ToolOutput>>>>>;
type PendingEnv = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<WorkerEnvInfo>>>>>;
type PendingHook = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<RemoteHookOutcome>>>>>;

#[path = "remote_exec/inference.rs"]
mod inference;
pub(crate) use inference::infer;

struct Client {
    inference: inference::PendingStreams,
    announced_name: Option<String>,
    client_env: Option<String>,
    frames: mpsc::UnboundedSender<Frame>,
    alive: Arc<AtomicBool>,
    pending: Pending,
    pending_env: PendingEnv,
    pending_hook: PendingHook,
}

const GLOBAL_POOL_KEY: &str = "__default__";
static CLIENTS: std::sync::LazyLock<tokio::sync::Mutex<HashMap<String, Arc<Client>>>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn fail_all(pending: &Pending, pending_env: &PendingEnv, pending_hook: &PendingHook, reason: &str) {
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    for (_, tx) in pending.drain() {
        if tx.send(Err(anyhow::anyhow!("{reason}"))).is_err() {
            crate::logging::debug("Execution worker failure receiver already dropped");
        }
    }
    let mut pending_env = pending_env.lock().unwrap_or_else(|e| e.into_inner());
    for (_, tx) in pending_env.drain() {
        if tx.send(Err(anyhow::anyhow!("{reason}"))).is_err() {
            crate::logging::debug("Remote event receiver disconnected before delivery");
        }
    }
    let mut pending_hook = pending_hook.lock().unwrap_or_else(|e| e.into_inner());
    for (_, tx) in pending_hook.drain() {
        if tx.send(Err(anyhow::anyhow!("{reason}"))).is_err() {
            crate::logging::debug("Remote event receiver disconnected before delivery");
        }
    }
}

fn spawn_client_io<R, W>(
    reader: R,
    mut writer: W,
    child: Option<tokio::process::Child>,
    announced_name: Option<String>,
    client_env: Option<String>,
) -> (Arc<Client>, tokio::sync::oneshot::Receiver<()>)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let inference = inference::PendingStreams::default();
    let pending: Pending = Arc::default();
    let pending_env: PendingEnv = Arc::default();
    let pending_hook: PendingHook = Arc::default();
    let alive = Arc::new(AtomicBool::new(true));
    let reader_alive = Arc::clone(&alive);
    let (frames, mut outgoing) = mpsc::unbounded_channel::<Frame>();

    // The writer task owns the optional child, so closing the channel ends the worker.
    let mut writer_task = tokio::spawn(async move {
        let _child = child;
        while let Some(frame) = outgoing.recv().await {
            let Ok(mut line) = serde_json::to_string(&frame) else {
                continue;
            };
            line.push('\n');
            if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
    });

    let reader_pending = Arc::clone(&pending);
    let reader_env = Arc::clone(&pending_env);
    let reader_hook = Arc::clone(&pending_hook);
    let (eof, disconnected) = tokio::sync::oneshot::channel();
    let streams = inference.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        let writer_result = loop {
            let line = tokio::select! {
                result = &mut writer_task => break result,
                line = lines.next_line() => line,
            };
            let Ok(Some(line)) = line else {
                writer_task.abort();
                break writer_task.await;
            };
            match serde_json::from_str::<Frame>(&line) {
                Ok(Frame::InferEvent { id, event }) => streams.event(id, *event),
                Ok(Frame::InferEnd { id, error }) => streams.end(id, error),
                Ok(Frame::Result {
                    id,
                    output,
                    title,
                    metadata,
                    images,
                    error,
                }) => {
                    let tx = reader_pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    if let Some(tx) = tx
                        && tx
                            .send(match error {
                                Some(error) => Err(anyhow::anyhow!("{error}")),
                                None => Ok(ToolOutput {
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
                                }),
                            })
                            .is_err()
                    {
                        crate::logging::debug(&format!(
                            "Execution result receiver dropped for call {id}"
                        ));
                    }
                }
                Ok(Frame::EnvInfo { id, info }) => {
                    if let Some(tx) = reader_env
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id)
                        && tx.send(Ok(info)).is_err()
                    {
                        crate::logging::debug("Remote event receiver disconnected before delivery");
                    }
                }
                Ok(Frame::HookResult { id, outcome }) => {
                    if let Some(tx) = reader_hook
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id)
                        && tx.send(Ok(outcome)).is_err()
                    {
                        crate::logging::debug("Remote event receiver disconnected before delivery");
                    }
                }
                Ok(Frame::OutputChunk { id, stream, data }) => {
                    crate::logging::debug(&format!(
                        "Execution worker chunk call={id} stream={stream} bytes={}",
                        data.len()
                    ));
                }
                _ => {}
            }
        };
        if let Err(error) = writer_result
            && !error.is_cancelled()
        {
            crate::logging::warn("Execution worker writer task panicked");
        }
        reader_alive.store(false, Ordering::Relaxed);
        streams.disconnect();
        ENV_CHANGED.notify_waiters();
        fail_all(
            &reader_pending,
            &reader_env,
            &reader_hook,
            "execution worker disconnected",
        );
        drop(eof);
    });

    (
        Arc::new(Client {
            inference,
            announced_name,
            client_env,
            frames,
            alive,
            pending,
            pending_env,
            pending_hook,
        }),
        disconnected,
    )
}

/// Observe the live dedicated client in the dispatch pool, without starting a
/// worker or turning an anonymous slot's display label into a machine name.
pub(crate) async fn selected_worker_usage(
    session_id: &str,
    submitting_env: Option<&str>,
) -> (Option<String>, Option<bool>) {
    let client = if session_id.starts_with(SWARM_CHILD_PREFIX) {
        swarm_target(session_id)
            .ok()
            .and_then(|target| swarm_worker(&target))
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
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        return swarm_client(session_id).await;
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
    if session_id.starts_with(SWARM_CHILD_PREFIX) {
        let target = swarm_target(session_id)?;
        return swarm_worker(&target).context("swarm worker is offline");
    }
    let has_dedicated = SESSION_WORKERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(session_id);
    let pool_key = if has_dedicated {
        session_id.to_string()
    } else {
        GLOBAL_POOL_KEY.to_string()
    };
    let config = session_worker_config(session_id)
        .context("no execution worker is configured for session")?;
    let mut pool = CLIENTS.lock().await;
    if let Some(client) = pool.get(&pool_key)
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
    pool.insert(pool_key, Arc::clone(&client));
    Ok((client, config.working_dir))
}

/// Tells the worker to stop a call whose runtime future was dropped, for
/// example when the user interrupts a turn.
struct CancelOnDrop {
    client: Arc<Client>,
    id: u64,
    armed: bool,
}
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.client
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
            if self
                .client
                .frames
                .send(Frame::Cancel { id: self.id })
                .is_err()
            {
                crate::logging::debug(&format!(
                    "Execution worker disconnected before cancel {}",
                    self.id
                ));
            }
        }
    }
}

/// Run one routed tool call in the execution environment.
pub(crate) async fn execute(name: &str, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
    if name == "bash" && input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
        return execute_background(input, ctx).await;
    }
    call(name, input, ctx).await
}

/// `bash` with `run_in_background`: the command runs in the foreground of the
/// worker while the runtime's background manager owns the pending call, so
/// `bg`, completion notices and wakeups all work without leaving the runtime.
async fn execute_background(mut input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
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
    if let Some(fields) = input.as_object_mut() {
        fields.insert("run_in_background".into(), Value::Bool(false));
        fields.insert("timeout".into(), BACKGROUND_COMMAND_TIMEOUT_MS.into());
    }
    let task_ctx = ctx.clone();
    let handle = tokio::spawn(async move { call("bash", input, &task_ctx).await });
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
    let delivery = if wake {
        "The agent will be woken when the task completes."
    } else if notify {
        "You will be notified when the task completes."
    } else {
        "Notifications disabled."
    };
    Ok(ToolOutput::new(format!(
        "Command started in background as requested.\n\nTask ID: {}\nName: {}\n\n{}\n\n{}",
        info.task_id,
        display_name,
        delivery,
        super::BACKGROUND_WAIT_GUIDANCE
    )))
}

async fn call(name: &str, input: Value, ctx: &ToolContext) -> Result<ToolOutput> {
    let (client, configured_dir) = client_for(&ctx.session_id).await?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    client
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);
    let mut guard = CancelOnDrop {
        client: Arc::clone(&client),
        id,
        armed: true,
    };
    let working_dir = configured_dir.or_else(|| ctx.working_dir.clone());
    client
        .frames
        .send(Frame::Call {
            id,
            name: name.into(),
            input,
            session_id: ctx.session_id.clone(),
            message_id: ctx.message_id.clone(),
            tool_call_id: ctx.tool_call_id.clone(),
            working_dir,
        })
        .map_err(|_| {
            anyhow::anyhow!(
                "execution worker disconnected.{}",
                env_hint(&ctx.session_id)
            )
        })?;
    let result = rx.await.map_err(|_| {
        anyhow::anyhow!(
            "execution worker disconnected.{}",
            env_hint(&ctx.session_id)
        )
    })?;
    guard.armed = false;
    result.map_err(|e| {
        let text = e.to_string();
        if text.contains("execution worker disconnected") {
            anyhow::anyhow!("{text}.{}", env_hint(&ctx.session_id))
        } else {
            e
        }
    })
}

/// Probe the remote execution environment's OS, arch, hostname, cwd, and git branch.
pub async fn probe_env(session_id: &str, working_dir: Option<PathBuf>) -> Result<WorkerEnvInfo> {
    let (client, configured_dir) = client_for(session_id).await?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    client
        .pending_env
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);
    client
        .frames
        .send(Frame::ProbeEnv {
            id,
            working_dir: configured_dir.or(working_dir),
        })
        .map_err(|_| anyhow::anyhow!("execution worker disconnected"))?;
    rx.await
        .map_err(|_| anyhow::anyhow!("execution worker disconnected"))?
}

/// Run a shell hook command inside the session's remote execution environment
/// so untrusted hook scripts never execute in a shared multi-tenant runtime.
pub async fn run_hook(
    session_id: &str,
    command: &str,
    stdin_json: &str,
    working_dir: Option<PathBuf>,
    timeout_ms: u64,
) -> Result<RemoteHookOutcome> {
    let (client, configured_dir) = client_for(session_id).await?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    client
        .pending_hook
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);
    client
        .frames
        .send(Frame::RunHook {
            id,
            command: command.into(),
            stdin_json: stdin_json.into(),
            working_dir: configured_dir.or(working_dir),
            timeout_ms,
        })
        .map_err(|_| anyhow::anyhow!("execution worker disconnected"))?;
    rx.await
        .map_err(|_| anyhow::anyhow!("execution worker disconnected"))?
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
#[cfg(test)]
use worker::*;
pub use worker::{
    connect_worker_to_gateway, connect_worker_to_gateway_ready, run_worker, run_worker_stdio,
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
