//! Harness API bridge: exposes the stable versioned harness API on its own
//! Unix socket and translates to the internal (legacy) jcode protocol.
//!
//! Architecture (milestone 2 of docs/HARNESS_API_AND_DESKTOP_REWRITE.md):
//! - Listens on `~/.jcode/jcode-api.sock` (or `JCODE_API_SOCKET`).
//! - For each API client, dials the legacy daemon socket (`JCODE_SOCKET` or
//!   `~/.jcode/jcode.sock`) and speaks `subscribe`/`message`/... on its
//!   behalf.
//! - Translation is JSON-to-JSON so this crate does not depend on the heavy
//!   internal protocol types and cannot be broken by additive internal
//!   changes.
//!
//! This keeps the daemon untouched while the API surface stabilizes. Once
//! proven, the same translation can move in-process behind a `hello` sniff on
//! the main socket.
// Tests hold the std env/home serialization lock across awaits on purpose.
#![cfg_attr(test, allow(clippy::await_holding_lock))]

pub mod allocator;
pub mod background_progress;
pub mod timing;
pub mod translate;

#[cfg(all(test, unix))]
mod session_presence_tests;
#[cfg(all(test, unix))]
mod stdio_tests;

use anyhow::{Context, Result};
use jcode_harness_api::{API_VERSION_MAJOR, ApiEvent, ErrorCode, ServerFrame};
use serde_json::Value;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
// Unix sockets on Unix, named pipes on Windows, one API. Without this the
// bridge simply did not compile for Windows, so the SDK could not run there at
// all.
use jcode_transport::{Listener, Stream};

// Socket paths live in `jcode-harness-api` so clients and the bridge can never
// resolve different directories (they once did, and the desktop app could not
// connect as a result).
pub use jcode_harness_api::{api_socket_path, legacy_socket_path};

/// Frames above this size are transient (history, transcripts, file reads).
/// Their buffers are released instead of pinning that capacity for the rest
/// of the connection, and the allocator is asked to return the pages.
const LARGE_FRAME_BYTES: usize = 256 * 1024;

fn release_large_frame(buffer: &mut Vec<u8>) {
    if buffer.capacity() > LARGE_FRAME_BYTES {
        *buffer = Vec::new();
        allocator::trim();
    }
}

/// Capabilities the native daemon advertises in its ping reply. `None` means
/// the probe failed, not that the daemon advertised no capabilities.
///
/// Probe only an old, universally supported control request on a disposable
/// connection. Older daemons close that connection after ping, and may close
/// connections receiving unknown requests. Never probe on the session stream.
async fn daemon_capabilities(socket: &std::path::Path) -> Option<Vec<String>> {
    let probe = async {
        let mut stream = Stream::connect(socket).await.ok()?;
        write_json_line(&mut stream, &serde_json::json!({"type":"ping", "id":0}))
            .await
            .ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        read_frame(&mut reader, &mut line).await.ok()?;
        let reply: Value = serde_json::from_str(&line).ok()?;
        if reply["type"] != "pong" || reply["id"] != 0 {
            return None;
        }
        Some(
            reply["capabilities"]
                .as_array()
                .map(|caps| {
                    caps.iter()
                        .filter_map(|cap| cap.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        )
    };
    tokio::time::timeout(std::time::Duration::from_millis(500), probe)
        .await
        .ok()
        .flatten()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DaemonUserConnections {
    session_ids: std::collections::HashSet<String>,
    session_dirs: std::collections::BTreeMap<String, String>,
}

/// Fresh source-daemon connections. A disposable Ping never subscribes,
/// resumes, or creates a session. Failed snapshots clear connection presence.
async fn daemon_user_connections(socket: &std::path::Path) -> DaemonUserConnections {
    let probe = async {
        let mut stream = Stream::connect(socket)
            .await
            .context("connect presence probe")?;
        write_json_line(&mut stream, &serde_json::json!({"type":"ping", "id":0})).await?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        read_frame(&mut reader, &mut line).await?;
        let reply: Value = serde_json::from_str(&line).context("parse presence pong")?;
        if reply["type"] != "pong" || reply["id"] != 0 {
            anyhow::bail!("presence probe received an uncorrelated reply");
        }
        // Older daemons do not advertise connection presence.
        if reply["user_connected_session_ids"].is_null() {
            return Ok(DaemonUserConnections::default());
        }
        let ids: Vec<String> = serde_json::from_value(reply["user_connected_session_ids"].clone())
            .context("parse connected session IDs")?;
        let session_ids: std::collections::HashSet<String> =
            ids.into_iter().filter(|id| !id.is_empty()).collect();
        let session_dirs = if reply["user_connected_session_dirs"].is_null() {
            std::collections::BTreeMap::new()
        } else {
            serde_json::from_value::<std::collections::BTreeMap<String, String>>(
                reply["user_connected_session_dirs"].clone(),
            )
            .unwrap_or_else(|_| {
                // Independent of the authenticated ID list. A bad optional
                // directory must not make every connected session disappear.
                eprintln!("Harness presence probe ignored malformed session directories");
                std::collections::BTreeMap::new()
            })
            .into_iter()
            .filter(|(id, dir)| session_ids.contains(id) && !dir.trim().is_empty())
            .collect()
        };
        Ok::<_, anyhow::Error>(DaemonUserConnections {
            session_ids,
            session_dirs,
        })
    };
    match tokio::time::timeout(std::time::Duration::from_millis(500), probe).await {
        Ok(Ok(presence)) => presence,
        Ok(Err(error)) => {
            eprintln!("Harness presence snapshot unavailable: {error:#}");
            DaemonUserConnections::default()
        }
        Err(_) => {
            eprintln!("Harness presence probe timed out, clearing connection presence");
            DaemonUserConnections::default()
        }
    }
}

/// Largest single request frame accepted from an API client, in bytes.
///
/// `read_line` grows its buffer until it finds a newline, so a client that
/// never sends one makes the bridge allocate without bound: one connection can
/// exhaust the host's memory, and the bridge serves every client on the
/// machine. A 32 MiB aggregate PDF budget expands to ~43 MiB of base64,
/// so 64 MiB leaves room for metadata while retaining a finite frame bound.
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;

/// Read one newline-delimited frame, refusing to buffer more than
/// `MAX_FRAME_BYTES`. Returns `Ok(0)` at end of stream, like `read_line`.
async fn read_frame<R>(reader: &mut R, line: &mut String) -> std::io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    line.clear();
    let mut limited = tokio::io::AsyncReadExt::take(reader, MAX_FRAME_BYTES);
    let read = limited.read_line(line).await?;
    // A full buffer with no terminator means the frame exceeded the cap (or is
    // exactly at it and unterminated); either way it cannot be trusted.
    if read as u64 == MAX_FRAME_BYTES && !line.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame exceeds {MAX_FRAME_BYTES} byte limit"),
        ));
    }
    Ok(read)
}

/// Cancellation-safe variant for the multiplexed client loop. Tokio guarantees
/// `read_until` retains bytes already appended to `frame` when another select
/// branch wins, unlike `read_line` with a temporary String.
async fn read_frame_bytes<R>(reader: &mut R, frame: &mut Vec<u8>) -> std::io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    // A cancelled read retains its prefix. Limit the remaining bytes, not
    // each invocation separately, or repeated cancellation defeats the cap.
    let remaining = MAX_FRAME_BYTES.saturating_sub(frame.len() as u64);
    let mut limited = tokio::io::AsyncReadExt::take(reader, remaining);
    limited.read_until(b'\n', frame).await?;
    if frame.len() as u64 >= MAX_FRAME_BYTES && !frame.ends_with(b"\n") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame exceeds {MAX_FRAME_BYTES} byte limit"),
        ));
    }
    Ok(frame.len())
}

/// Run the bridge accept loop forever.
#[cfg(unix)]
pub(crate) struct InstanceLock {
    _file: std::fs::File,
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Best effort: the flock is released by the fd close regardless, and a
        // leftover empty lock file is harmless (the next bridge re-locks it).
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Prepare the parent directory for a bridge socket or lock file.
/// When the path sits inside the resolved runtime directory, enforce `0700`
/// owner-checked directory invariants fail-closed.
fn ensure_socket_parent_dir(path: &std::path::Path, label: &str) -> Result<()> {
    ensure_socket_parent_dir_with_runtime(path, &jcode_harness_api::resolve_runtime_dir(), label)
}

fn ensure_socket_parent_dir_with_runtime(
    path: &std::path::Path,
    runtime_dir: &std::path::Path,
    label: &str,
) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent == runtime_dir {
        jcode_harness_api::ensure_private_runtime_dir(parent)
            .with_context(|| format!("prepare {label} runtime directory {}", parent.display()))?;
    } else {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create {label} directory {}", parent.display()))?;
    }
    Ok(())
}

/// Take the exclusive bridge lock beside the API socket, or report that a live
/// bridge already holds it. `flock` is released by the kernel when the holder
/// dies, so a crashed bridge never wedges the next one out.
#[cfg(unix)]
pub(crate) fn single_instance_lock(api_socket: &std::path::Path) -> Result<Option<InstanceLock>> {
    let path = api_socket.with_extension("lock");
    ensure_socket_parent_dir(&path, "bridge lock")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("open bridge lock {}", path.display()))?;
    let taken = jcode_sys::flock(&file, libc::LOCK_EX | libc::LOCK_NB).is_ok();
    Ok(taken.then_some(InstanceLock { _file: file, path }))
}

pub async fn run_bridge(api_socket: PathBuf, legacy_socket: PathBuf) -> Result<()> {
    // Only one bridge may own the socket.
    //
    // This is the fix for clients seeing "disconnected: harness API stream
    // closed" at random: every desktop client spawned a bridge on demand, and
    // each new bridge unlinked the live socket and bound its own. The older
    // bridges kept running with their connected clients, but the *pathname*
    // now pointed at the newest one, and each reconnect churned the same way.
    // Whoever lost the race had its clients dropped. Refusing to start when a
    // live bridge holds the lock makes on-demand spawning idempotent, which is
    // what every caller already assumes.
    #[cfg(unix)]
    let _lock = match single_instance_lock(&api_socket)? {
        Some(lock) => lock,
        None => {
            eprintln!(
                "harness API bridge: another bridge already owns {}; exiting",
                api_socket.display()
            );
            return Ok(());
        }
    };
    // A stale socket file blocks bind on Unix. On Windows there is no file to
    // remove: the pipe namespace is not the filesystem. Safe to unlink here
    // only because we hold the exclusive lock above, so no live bridge owns it.
    #[cfg(unix)]
    match std::fs::remove_file(&api_socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("remove stale API socket"),
    }
    ensure_socket_parent_dir(&api_socket, "API socket")?;
    // `mut` only on Windows: the named-pipe listener republishes a pipe
    // instance on every accept, so accepting takes `&mut self`. Unix's
    // UnixListener::accept takes `&self`, and an unconditional `mut` there is
    // an unused_mut warning, so the binding is declared per platform rather
    // than warning on every build.
    #[cfg(windows)]
    let mut listener = Listener::bind(&api_socket)
        .with_context(|| format!("bind API socket {}", api_socket.display()))?;
    #[cfg(unix)]
    let listener = Listener::bind(&api_socket)
        .with_context(|| format!("bind API socket {}", api_socket.display()))?;
    // Restrict the socket to its owner, matching the daemon socket it fronts.
    //
    // Without this the bridge widens access to everything behind it: the
    // daemon socket is 0600, but a default-umask bind here produced 0755, so
    // any local user could drive sessions, read transcripts, and spend the
    // owner's provider tokens. A bridge must never be more permissive than
    // the thing it bridges to.
    //
    // Unix only: a Windows named pipe carries an ACL rather than a file mode,
    // and the transport applies it when publishing the pipe.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&api_socket, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("restrict API socket {}", api_socket.display()))?;
    }
    eprintln!(
        "harness API bridge: listening on {} -> {}",
        api_socket.display(),
        legacy_socket.display()
    );
    loop {
        let (stream, _) = listener.accept().await?;
        let legacy = legacy_socket.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_api_client(stream, legacy).await {
                eprintln!("harness API bridge: client ended: {error:#}");
            }
            // A closed client drops its translation state and buffers.
            allocator::trim();
        });
    }
}

async fn handle_api_client(stream: Stream, legacy_socket: PathBuf) -> Result<()> {
    let (read_half, write_half) = stream.into_split();
    run_bridge_stream(read_half, write_half, legacy_socket).await
}

/// Serve the process's stdin/stdout as one API connection.
///
/// Read stdin on a plain thread, not Tokio's blocking pool: Tokio stdin cannot
/// be cancelled and otherwise prevents process exit when the daemon disconnects
/// while SSH still holds stdin open. This entrypoint is for a CLI process only.
#[cfg(unix)]
pub async fn run_bridge_stdio(legacy_socket: PathBuf) -> Result<()> {
    run_bridge_stdio_with_cleanup(legacy_socket, false).await
}

#[cfg(unix)]
pub async fn run_bridge_stdio_with_cleanup(
    legacy_socket: PathBuf,
    cleanup_on_eof: bool,
) -> Result<()> {
    let (input, mut writer) = std::os::unix::net::UnixStream::pair()?;
    input.set_nonblocking(true)?;
    let input = tokio::net::UnixStream::from_std(input)?;
    std::thread::Builder::new()
        .name("api-stdin".into())
        .spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut writer);
            let _ = writer.shutdown(std::net::Shutdown::Write);
        })?;
    let mode = if cleanup_on_eof {
        BridgeMode::CleanupOnEof
    } else {
        BridgeMode::Standard
    };
    run_bridge_stream_inner(input, tokio::io::stdout(), legacy_socket, mode).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BridgeMode {
    Standard,
    CleanupOnEof,
    LiveHandoff,
}

/// Serve one stable API connection over a duplex byte stream, including SSH
/// stdio. No API listener or filesystem socket is created for this connection.
pub async fn run_bridge_stream<R, W>(
    read_half: R,
    write_half: W,
    legacy_socket: PathBuf,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    run_bridge_stream_inner(read_half, write_half, legacy_socket, BridgeMode::Standard).await
}

/// An embedded observer joining a live terminal session. Unlike a regular
/// attach, reusing the socket path must not revive a saved chat on disk.
pub async fn run_live_bridge_stream<R, W>(
    read_half: R,
    write_half: W,
    legacy_socket: PathBuf,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    run_bridge_stream_inner(
        read_half,
        write_half,
        legacy_socket,
        BridgeMode::LiveHandoff,
    )
    .await
}

async fn run_bridge_stream_inner<R, W>(
    read_half: R,
    mut write_half: W,
    legacy_socket: PathBuf,
    mode: BridgeMode,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let mut pending = timing::Pending::default();

    // 1. Handshake: first frame must be hello with a compatible version.
    read_frame(&mut reader, &mut line).await?;
    // A malformed first frame used to abort the task, closing the connection
    // with no reply at all: the client saw only an EOF and could not tell a
    // protocol mistake from a crashed bridge. Say what was wrong, then close.
    let hello: Value = match serde_json::from_str(line.trim()) {
        Ok(value) => value,
        Err(error) => {
            let frame = ServerFrame::event(ApiEvent::Error {
                code: ErrorCode::InvalidRequest,
                message: format!("first frame must be a JSON `hello`: {error}"),
            });
            write_json_line(&mut write_half, &frame).await?;
            return Ok(());
        }
    };
    let reply_to = hello["id"].as_u64().unwrap_or(0);
    let named_usage = hello["named_token_usage"].as_bool().unwrap_or(false);
    let client_name = hello_client_name(&hello);
    let compatible = hello["req"] == "hello"
        && hello["min_version"].as_u64().unwrap_or(0) <= u64::from(API_VERSION_MAJOR)
        && hello["max_version"].as_u64().unwrap_or(0) >= u64::from(API_VERSION_MAJOR);
    if !compatible {
        let frame = ServerFrame::reply(
            reply_to,
            ApiEvent::Error {
                code: ErrorCode::UnsupportedVersion,
                message: format!(
                    "bridge speaks API v{API_VERSION_MAJOR}; this client asked for v{}..=v{}",
                    hello["min_version"].as_u64().unwrap_or(0),
                    hello["max_version"].as_u64().unwrap_or(0),
                ),
            },
        );
        write_json_line(&mut write_half, &frame).await?;
        return Ok(());
    }
    let hello_at = std::time::Instant::now();
    // Do not claim a usable connection before the native daemon is reachable.
    let legacy = Stream::connect(&legacy_socket)
        .await
        .with_context(|| format!("connect legacy socket {}", legacy_socket.display()))?;
    let daemon_connected = hello_at.elapsed();
    let daemon_caps = daemon_capabilities(&legacy_socket)
        .await
        .unwrap_or_default();
    timing::log(&format!(
        "hello client={client_name} first_frame={:.1}ms daemon_connect={:.1}ms daemon_caps={:.1}ms",
        timing::ms(pending.connection_age() - hello_at.elapsed()),
        timing::ms(daemon_connected),
        timing::ms(hello_at.elapsed() - daemon_connected),
    ));
    let user_connections_supported = daemon_caps.iter().any(|cap| cap == "session_connections");
    let live_attach_supported = daemon_caps.iter().any(|cap| cap == "live_attach");
    let runtime_commands_supported = daemon_caps.iter().any(|cap| cap == "runtime_commands");
    let session_tools_supported = daemon_caps.iter().any(|cap| cap == "session_tools");
    let soft_interrupt_ids_supported = daemon_caps.iter().any(|cap| cap == "soft_interrupt_ids");
    let hello_ok = ServerFrame::reply(
        reply_to,
        ApiEvent::HelloOk {
            version: API_VERSION_MAJOR,
            server: format!("jcode-harness-api-bridge/{}", env!("CARGO_PKG_VERSION")),
            capabilities: [
                "sessions",
                "streaming",
                "text_framing",
                "tool_output_delta",
                "turn_stop_reasons",
                "turn_outcome",
                "side_panel",
                "persisted_session_discovery",
                "runtime_info",
                "api_key_provisioning",
                "auth_changed_notification",
                "usage_invalidation",
                "named_token_usage",
                "session_archive",
                "session_retention",
                "session_files",
                "session_fork",
                "todo_state",
            ]
            .into_iter()
            .map(str::to_string)
            .chain(
                daemon_caps
                    .iter()
                    .filter(|cap| cap.as_str() == "mcp_ready")
                    .cloned(),
            )
            .chain(user_connections_supported.then(|| "session_connections".to_string()))
            .chain(runtime_commands_supported.then(|| "runtime_commands".to_string()))
            .chain(session_tools_supported.then(|| "session_tools".to_string()))
            .chain(
                daemon_caps
                    .iter()
                    .filter(|cap| cap.as_str() == "session_tool_policy")
                    .cloned(),
            )
            .chain(
                ["soft_interrupt_ids", "background_tool_result"]
                    .into_iter()
                    .filter(|_| soft_interrupt_ids_supported)
                    .map(str::to_string),
            )
            .collect(),
        },
    );
    write_json_line(&mut write_half, &hello_ok).await?;

    // 2. Dial the legacy daemon for this client.
    let (legacy_read, mut legacy_write) = legacy.into_split();
    let mut legacy_reader = BufReader::new(legacy_read);

    let mut state =
        translate::BridgeState::with_crash_on_disconnect(client_name.starts_with("jcode-desktop-"));
    state.session_tools_supported = session_tools_supported;
    state.supports_tool_output_delta = hello["supports_tool_output_delta"]
        .as_bool()
        .unwrap_or(false);
    state.session_tool_policy_supported =
        daemon_caps.iter().any(|cap| cap == "session_tool_policy");
    state.supports_user_response = hello["supports_user_response"].as_bool().unwrap_or(false);
    state.client_name = daemon_client_name(&hello);
    state.runtime_commands_supported = runtime_commands_supported;
    state.soft_interrupt_ids_supported = soft_interrupt_ids_supported;
    state.require_live = mode == BridgeMode::LiveHandoff;

    // 3. Pump both directions in one select loop so translation state stays
    //    single-threaded.
    let mut api_frame = Vec::new();
    let mut legacy_frame = Vec::new();
    loop {
        tokio::select! {
            // A busy daemon can keep the legacy socket continuously readable.
            // Prefer client requests so locally answered operations such as
            // list_sessions cannot sit behind an unbounded event broadcast.
            biased;
            n = read_frame_bytes(&mut reader, &mut api_frame) => {
                let n = match n {
                    Ok(n) => n,
                    // An oversized frame is unrecoverable: the stream is now
                    // mid-frame with no way to resynchronise. Report and close.
                    Err(error) => {
                        let frame = ServerFrame::event(ApiEvent::Error {
                            code: ErrorCode::InvalidRequest,
                            message: error.to_string(),
                        });
                        write_json_line(&mut write_half, &frame).await?;
                        return Ok(());
                    }
                };
                if n == 0 {
                    if mode == BridgeMode::CleanupOnEof && let Some((session, cancel)) = state.eof_cleanup() {
                        if let Some(cancel) = cancel {
                            tokio::time::timeout(std::time::Duration::from_secs(2), write_json_line(&mut legacy_write, &cancel)).await.context("EOF cancellation timed out")??;
                        }
                        tokio::task::block_in_place(|| translate::BridgeState::archive_owned_session(&session)).map_err(anyhow::Error::msg)?;
                    }
                    return Ok(());
                }
                if api_frame.iter().all(u8::is_ascii_whitespace) {
                    api_frame.clear();
                    continue;
                }
                let parsed = serde_json::from_slice(&api_frame);
                api_frame.clear();
                release_large_frame(&mut api_frame);
                let received = std::time::Instant::now();
                let request: Value = match parsed {
                    Ok(value) => value,
                    Err(error) => {
                        // No `reply_to`: the id lived in the frame that failed
                        // to parse, so there is nothing to correlate against.
                        let frame = ServerFrame::event(ApiEvent::Error {
                            code: ErrorCode::InvalidRequest,
                            message: error.to_string(),
                        });
                        write_json_line(&mut write_half, &frame).await?;
                        continue;
                    }
                };
                // The initial bounded probe may have timed out while the daemon
                // was busy. A missing advertised capability is only a snapshot,
                // not a permanent rejection. Recheck on a disposable connection
                // before dispatch, without reattaching or replaying anything on
                // the live session stream.
                if request["req"] == "runtime_command" && !state.runtime_commands_supported {
                    match daemon_capabilities(&legacy_socket).await {
                        Some(capabilities) => {
                            state.runtime_commands_supported = capabilities.iter().any(|cap| cap == "runtime_commands");
                        }
                        None => {
                            write_json_line(&mut write_half, &ServerFrame::reply(
                                request["id"].as_u64().unwrap_or(0),
                                ApiEvent::Error {
                                    code: ErrorCode::Internal,
                                    message: "Could not verify runtime command support because the daemon capability probe failed. Retry the command once the runtime is responsive. The command was not executed.".into(),
                                },
                            )).await?;
                            continue;
                        }
                    }
                }
                // An already-running older TUI daemon ignores require_live.
                // Check its connected users, not a list assembled from disk.
                // A failed or unsupported probe must also fail closed.
                if state.require_live && !live_attach_supported && request["req"] == "attach_session" {
                    let target = request["session_id"].as_str().unwrap_or_default();
                    if !daemon_user_connections(&legacy_socket).await.session_ids.contains(target) {
                        write_json_line(&mut write_half, &ServerFrame::reply(
                            request["id"].as_u64().unwrap_or(0),
                            ApiEvent::Error {
                                code: ErrorCode::UnknownSession,
                                message: format!("Could not confirm a live connection for session '{target}' on this daemon"),
                            },
                        )).await?;
                        continue;
                    }
                }
                if request["req"] == "list_sessions" {
                    let presence = if user_connections_supported {
                        daemon_user_connections(&legacy_socket).await
                    } else {
                        DaemonUserConnections::default()
                    };
                    state.user_connected_sessions = presence.session_ids;
                    state.user_connected_session_dirs = presence.session_dirs;
                }
                // Translation may inspect persisted session/archive files. Tell
                // Tokio before entering that synchronous region so it can keep
                // the accept loop and fresh-client handshakes scheduled.
                let translate_started = std::time::Instant::now();
                let outbound = tokio::task::block_in_place(|| {
                    state.api_request_to_legacy(&request)
                });
                if let Some(id) = request["id"].as_u64() {
                    pending.begin(
                        id,
                        request["req"].as_str().unwrap_or("?"),
                        received,
                        translate_started.elapsed(),
                    );
                }
                let heavy = allocator::request_is_heavy(&request);
                drop(request);
                for out in outbound {
                    match out {
                        translate::Outbound::Legacy(value) => {
                            write_json_line(&mut legacy_write, &value).await?;
                        }
                        translate::Outbound::Reply(frame) => {
                            write_frame_timed(&mut write_half, &frame, &mut pending, "bridge", named_usage).await?;
                        }
                    }
                }
                if heavy {
                    allocator::trim();
                }
            }
            n = read_frame_bytes(&mut legacy_reader, &mut legacy_frame) => {
                if n? == 0 {
                    let frame = ServerFrame::event(ApiEvent::Error {
                        code: ErrorCode::Internal,
                        message: "daemon connection closed".into(),
                    });
                    write_json_line(&mut write_half, &frame).await?;
                    return Ok(());
                }
                if legacy_frame.iter().all(u8::is_ascii_whitespace) {
                    legacy_frame.clear();
                    continue;
                }
                let parsed = serde_json::from_slice(&legacy_frame);
                let large = legacy_frame.capacity() > LARGE_FRAME_BYTES;
                legacy_frame.clear();
                let event: Value = match parsed {
                    Ok(value) => value,
                    Err(_) => {
                        release_large_frame(&mut legacy_frame);
                        continue;
                    }
                };
                // Only a few replies read persisted session files. Streaming
                // deltas are pure translation, and routing each one through
                // block_in_place handed the worker core to a fresh blocking
                // thread per event: a busy session grew the bridge to 69 idle
                // threads, each pinning its own allocator arena.
                let translate_started = std::time::Instant::now();
                let frames = if translate::legacy_event_may_block(&event) {
                    tokio::task::block_in_place(|| state.legacy_event_to_api(&event))
                } else {
                    state.legacy_event_to_api(&event)
                };
                let translated = translate_started.elapsed();
                if translated > timing::SLOW_TRANSLATE {
                    timing::log(&format!(
                        "slow_event {} translate={:.1}ms",
                        event["type"].as_str().unwrap_or("?"),
                        timing::ms(translated),
                    ));
                }
                drop(event);
                for frame in frames {
                    write_frame_timed(&mut write_half, &frame, &mut pending, "daemon", named_usage).await?;
                }
                if large {
                    release_large_frame(&mut legacy_frame);
                }
            }
        }
    }
}

/// Write a frame and, if it answers a timed request, log that request.
async fn write_frame_timed<W>(
    writer: &mut W,
    frame: &ServerFrame,
    pending: &mut timing::Pending,
    source: &str,
    named_usage: bool,
) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    let mut line = if named_usage && matches!(frame.event, ApiEvent::TokenUsage { .. }) {
        let mut wire = serde_json::to_value(frame)?;
        if let Some(fields) = wire.as_object_mut() {
            for (old, new) in [("input", "input_tokens"), ("output", "output_tokens")] {
                if let Some(count) = fields.remove(old) {
                    fields.insert(new.into(), count);
                }
            }
        }
        serde_json::to_string(&wire)?
    } else {
        serde_json::to_string(frame)?
    };
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    if let Some(reply_to) = frame.reply_to {
        // Avoid a second serialization of large replies just for the name.
        // Missing event names remain empty timing labels, not request failures.
        let event = line
            .split_once("\"ev\":\"")
            .and_then(|(_, rest)| rest.split('"').next())
            .unwrap_or("");
        pending.finish(reply_to, event, line.len(), source);
    }
    Ok(())
}

async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: ?Sized + serde::Serialize,
{
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(all(test, unix))]
mod runtime_command_compat_tests;

#[cfg(all(test, unix))]
mod public_acceptance_tests {
    use super::*;
    use serde_json::json;
    use std::ffi::OsString;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    #[tokio::test(flavor = "multi_thread")]
    async fn stdio_stream_handshake_ping_and_eof() {
        let path = std::env::temp_dir().join(format!(
            "jcode-stdio-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let (client, bridge) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(bridge);
        let task = tokio::spawn(run_bridge_stream(read, write, path.clone()));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut reader = BufReader::new(client_read);
        write_json_line(&mut client_write, &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"stdio-test"})).await.unwrap();
        let (_daemon, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["ev"],
            "hello_ok"
        );
        write_json_line(&mut client_write, &json!({"v":1,"id":2,"req":"ping"}))
            .await
            .unwrap();
        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let pong: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(pong["ev"], "pong");
        assert_eq!(pong["reply_to"], 2);
        drop(client_write);
        drop(reader);
        tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(listener);
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn stdio_does_not_confirm_handshake_when_native_daemon_is_missing() {
        let (mut client, bridge) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(bridge);
        let task = tokio::spawn(run_bridge_stream(
            read,
            write,
            PathBuf::from("/nonexistent-jcode-stdio-test/daemon.sock"),
        ));
        write_json_line(
            &mut client,
            &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1}),
        )
        .await
        .unwrap();
        let error = task.await.unwrap().unwrap_err();
        assert!(error.to_string().contains("connect legacy socket"));
    }

    struct JcodeHomeGuard(Option<OsString>);

    impl Drop for JcodeHomeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => jcode_env::set_var("JCODE_HOME", value),
                None => jcode_env::remove_var("JCODE_HOME"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn public_socket_keeps_its_attachment_after_another_sessions_state() {
        let _home_lock = translate::jcode_home_test_lock();
        let root = std::env::temp_dir().join(format!(
            "jcode-api-attachment-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let previous_home = jcode_env::var_os("JCODE_HOME");
        jcode_env::set_var("JCODE_HOME", &root);
        let _home_guard = JcodeHomeGuard(previous_home);
        let sessions = root.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("session_alpha.json"),
            json!({"working_dir": "/workspace/alpha", "messages": []}).to_string(),
        )
        .unwrap();
        let api_path = root.join("api.sock");
        let legacy_path = root.join("legacy.sock");
        let legacy_listener = UnixListener::bind(&legacy_path).unwrap();

        let fake_daemon = tokio::spawn(async move {
            let (stream, _) = legacy_listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            let mut attached_state_id = None;
            while let Some(line) = lines.next_line().await.unwrap() {
                let request: Value = serde_json::from_str(&line).unwrap();
                match request["type"].as_str() {
                    Some("state") if attached_state_id.is_none() => {
                        let id = request["id"].as_u64().unwrap();
                        attached_state_id = Some(id);
                        write_json_line(
                            &mut write,
                            &json!({"type":"state", "id":id, "session_id":"session_alpha"}),
                        )
                        .await
                        .unwrap();
                    }
                    Some("message") => {
                        assert_eq!(request["content"], "public boundary prompt");
                        return;
                    }
                    _ => {}
                }
                if attached_state_id.is_some() {
                    write_json_line(
                        &mut write,
                        &json!({"type":"state", "id":999_999, "session_id":"session_beta"}),
                    )
                    .await
                    .unwrap();
                    attached_state_id = None;
                }
            }
            panic!("API connection closed before the message reached the attached session");
        });

        let bridge = tokio::spawn(run_bridge(api_path.clone(), legacy_path));
        let stream = loop {
            match UnixStream::connect(&api_path).await {
                Ok(stream) => break stream,
                Err(_) => tokio::task::yield_now().await,
            }
        };
        let (read, mut write) = stream.into_split();
        let mut replies = BufReader::new(read).lines();
        for request in [
            json!({"id":1, "req":"hello", "min_version":1, "max_version":1, "client":"acceptance-test"}),
            json!({"id":2, "req":"attach_session", "session_id":"session_alpha"}),
        ] {
            write_json_line(&mut write, &request).await.unwrap();
            replies
                .next_line()
                .await
                .unwrap()
                .expect("public API reply");
        }
        write_json_line(
            &mut write,
            &json!({"id":3, "req":"send_message", "session_id":"session_alpha", "content":"public boundary prompt"}),
        )
        .await
        .unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(2), fake_daemon)
            .await
            .expect("message should cross the API/legacy boundary")
            .unwrap();
        bridge.abort();
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
#[path = "framing_tests.rs"]
mod framing_tests;

#[cfg(all(test, unix))]
mod single_instance_tests {
    /// Two bridges must never both own the API socket.
    ///
    /// They used to: `run_bridge` unlinked whatever socket file was there and
    /// bound its own, so every on-demand spawn silently evicted the live
    /// bridge and its clients reported "harness API stream closed".
    #[test]
    fn a_second_bridge_cannot_take_the_socket() {
        let dir = std::env::temp_dir().join(format!("jcode-bridge-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("jcode-api.sock");

        let first = super::single_instance_lock(&socket).unwrap();
        assert!(first.is_some(), "the first bridge must take the lock");
        assert!(
            super::single_instance_lock(&socket).unwrap().is_none(),
            "a second bridge must be refused while the first is alive"
        );

        // Once the owner is gone the lock is available again, so a crashed
        // bridge never wedges its replacement out.
        drop(first);
        assert!(super::single_instance_lock(&socket).unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_dir_parent_fails_closed_on_symlink() {
        let base =
            std::env::temp_dir().join(format!("jcode-bridge-symlink-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let socket = link.join("jcode-api.sock");
        assert!(
            super::ensure_socket_parent_dir_with_runtime(&socket, &link, "API socket").is_err(),
            "bridge must refuse a symlinked runtime directory"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(all(test, unix))]
mod socket_permission_tests {
    /// The API socket must never be more permissive than the daemon socket it
    /// fronts.
    ///
    /// This regressed once: `UnixListener::bind` applies the process umask, so
    /// the socket landed at 0755 while the daemon socket it bridges to is
    /// 0600. Every guarantee behind the daemon socket was then reachable by
    /// any local user, including reading transcripts and spending the owner's
    /// provider tokens.
    #[tokio::test]
    async fn the_api_socket_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("jcode-api-perm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let api_socket = dir.join("api.sock");
        let legacy_socket = dir.join("daemon.sock");

        let bridge_socket = api_socket.clone();
        let handle = tokio::spawn(async move {
            let _ = super::run_bridge(bridge_socket, legacy_socket).await;
        });

        // Wait for the bind, which happens before the accept loop.
        let mut mode = None;
        for _ in 0..100 {
            if let Ok(meta) = std::fs::metadata(&api_socket) {
                mode = Some(meta.permissions().mode() & 0o777);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            mode,
            Some(0o600),
            "API socket must be owner-only (0600); a wider mode exposes every \
             session behind the bridge to other local users"
        );
    }
}

#[cfg(all(test, unix))]
mod fragmented_reply_tests {
    use super::*;
    use serde_json::json;
    use tokio::net::UnixListener;

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_history_replies_survive_api_requests_between_fragments() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let path = std::env::temp_dir().join(format!("jcode-fragments-{}-{}.sock", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            let listener = UnixListener::bind(&path).unwrap();
            let (client, bridge) = tokio::io::duplex(4 * 1024 * 1024);
            let (bridge_read, bridge_write) = tokio::io::split(bridge);
            let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, path.clone()));
            let (client_read, mut client_write) = tokio::io::split(client);
            let mut replies = BufReader::new(client_read).lines();
            write_json_line(&mut client_write, &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1})).await.unwrap();
            let (daemon, _) = listener.accept().await.unwrap();
            let (daemon_read, mut daemon_write) = daemon.into_split();
            let mut requests = BufReader::new(daemon_read).lines();
            assert_eq!(serde_json::from_str::<Value>(&replies.next_line().await.unwrap().unwrap()).unwrap()["ev"], "hello_ok");
            write_json_line(&mut client_write, &json!({"v":1,"id":2,"req":"attach_session","session_id":"fragment-session"})).await.unwrap();
            for _ in 0..3 {
                let request: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                if request["type"] == "state" {
                    write_json_line(&mut daemon_write, &json!({"type":"state","id":request["id"],"session_id":"fragment-session"})).await.unwrap();
                }
            }
            loop {
                let frame: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                if frame["ev"] == "attached" { break; }
            }
            for id in 3..6 {
                write_json_line(&mut client_write, &json!({"v":1,"id":id,"req":"get_history","session_id":"fragment-session"})).await.unwrap();
            }
            let mut history_ids = Vec::new();
            for _ in 0..3 {
                let request: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["type"], "get_history");
                history_ids.push(request["id"].clone());
            }
            for (index, id) in history_ids.into_iter().enumerate() {
                // Larger than the socket send buffer, forcing the bridge to
                // consume an unterminated prefix before API activity cancels it.
                let text = "x".repeat(1024 * 1024);
                let prefix = format!("{{\"type\":\"history\",\"id\":{id},\"session_id\":\"fragment-session\",\"messages\":[{{\"role\":\"assistant\",\"content\":\"{text}");
                daemon_write.write_all(prefix.as_bytes()).await.unwrap();
                let ping_id = 20 + index;
                write_json_line(&mut client_write, &json!({"v":1,"id":ping_id,"req":"ping"})).await.unwrap();
                let ping: Value = serde_json::from_str(&requests.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(ping["type"], "ping");
                daemon_write.write_all(b"\"}]}\n").await.unwrap();
                write_json_line(&mut daemon_write, &json!({"type":"pong","id":ping["id"]})).await.unwrap();
                let mut history_seen = false;
                let mut pong_seen = false;
                while !history_seen || !pong_seen {
                    let reply: Value = serde_json::from_str(&replies.next_line().await.unwrap().unwrap()).unwrap();
                    if reply["reply_to"] == index + 3 {
                        assert_eq!(reply["ev"], "history");
                        assert_eq!(reply["messages"][0]["content"], text);
                        history_seen = true;
                    }
                    if reply["reply_to"] == ping_id {
                        assert_eq!(reply["ev"], "pong");
                        pong_seen = true;
                    }
                }
            }
            drop(client_write);
            drop(replies);
            task.await.unwrap().unwrap();
            drop(listener);
            std::fs::remove_file(path).unwrap();
        }).await.expect("fragmented history requests must all receive correlated replies");
    }
}

fn hello_client_name(hello: &Value) -> &str {
    hello["client"].as_str().unwrap_or_default()
}

// Use the existing daemon client_name extension mechanism. Older daemons
// simply ignore this segment and older clients remain opted out.
fn daemon_client_name(hello: &Value) -> Option<String> {
    const TOKEN: &str = "inline_html_v1";
    // The public API requires explicit consent, even for a client whose
    // version string happens to contain the private daemon marker.
    let mut parts: Vec<_> = hello_client_name(hello)
        .split('/')
        .filter(|part| *part != TOKEN)
        .collect();
    if hello["supports_inline_html"] == true {
        parts.push(TOKEN);
    }
    let name = parts.join("/");
    (!name.is_empty()).then_some(name)
}

#[test]
fn inline_html_hello_opt_in() {
    let mut hello = serde_json::json!({"client":"jcode-ios/2"});
    assert_eq!(daemon_client_name(&hello).as_deref(), Some("jcode-ios/2"));
    hello["client"] = "jcode-ios/2/inline_html_v1".into();
    assert_eq!(daemon_client_name(&hello).as_deref(), Some("jcode-ios/2"));
    hello["supports_inline_html"] = true.into();
    assert_eq!(
        daemon_client_name(&hello).as_deref(),
        Some("jcode-ios/2/inline_html_v1")
    );
}
