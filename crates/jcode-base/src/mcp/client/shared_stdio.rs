//! Reuse an initialized stdio child in another local pool. No extra daemon:
//! the child owner lends its multiplexed handle, never its launch capability.
//! A lost connection fails outstanding calls. Only a later call may reconnect.

use super::{Backend, McpClient, McpHandle, McpServerConfig};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

const MAX_PEERS: usize = 64;
const MAX_CALLS: usize = 32;
const MAX_REQUEST_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn remove_private_routing(
    env: &mut HashMap<String, String>,
    explicit: &HashMap<String, String>,
) {
    for key in [
        "JCODE_SOCKET",
        "JCODE_READY_FD",
        "JCODE_RELOAD_AUTH_STATUS",
        "JCODE_CLIENT_FOCUS_KNOWN_PID",
        "JCODE_CLIENT_UNFOCUSED_PID",
        "JCODE_SPAWN_COMMAND",
        "JCODE_SPAWN_CWD",
        "JCODE_SPAWN_PROGRAM",
        "JCODE_SPAWN_TITLE",
        "JCODE_SERVER_OWNER_PID",
        "JCODE_PER_RUN_SERVER_OWNER_PID",
        "JCODE_SESSION_ID",
        "JCODE_TEMP_SERVER",
        "JCODE_TEMP_SERVER_IDLE_SECS",
        "JCODE_SERVER_SCOPE",
    ] {
        if !explicit.contains_key(key) {
            env.remove(key);
        }
    }
}

#[test]
fn routing_is_not_inherited_but_explicit_and_tenant_settings_survive() {
    let explicit = HashMap::from([("JCODE_SOCKET".into(), "configured".into())]);
    let mut env = explicit.clone();
    env.insert("JCODE_CLIENT_FOCUS_KNOWN_PID".into(), "123".into());
    env.insert("JCODE_READY_FD".into(), "75".into());
    env.insert("JCODE_RELOAD_AUTH_STATUS".into(), "{}".into());
    env.insert("JCODE_SERVERLESS_TENANT".into(), "test-tenant".into());
    remove_private_routing(&mut env, &explicit);
    assert_eq!(env.len(), 2);
    assert_eq!(env["JCODE_SOCKET"], "configured");
    assert_eq!(env["JCODE_SERVERLESS_TENANT"], "test-tenant");
}

#[cfg(test)]
mod shared_stdio_runtime_tests {
    use super::*;

    #[test]
    fn shared_stdio_socket_path_fits_macos_sun_path_and_rejects_symlink_subdir_or_overlong_dir() {
        let _lock = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).expect("create home");
        let _home_guard = jcode_env::EnvVarGuard::set("JCODE_HOME", &home);

        let config = McpServerConfig {
            command: "echo".to_string(),
            args: vec!["hi".to_string()],
            env: HashMap::new(),
            shared: true,
            transport: None,
            url: None,
            headers: HashMap::new(),
            enabled: None,
            disabled: None,
            timeout_secs: None,
        };

        // Simulate a realistic 55-byte macOS confstr(_CS_DARWIN_USER_TEMP_DIR) + /jcode
        // runtime dir (total 61 bytes) and verify the resulting MCP socket stays well
        // within macOS's 103-byte sun_path limit.
        let base = temp.path();
        let base_len = base.as_os_str().len();
        let target_rt_len = 61usize.max(base_len + 8);
        let pad = target_rt_len.saturating_sub(base_len + 1);
        let macos_like_rt = base.join("r".repeat(pad));
        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &macos_like_rt);
            let path = socket_path("test-mcp", &config, &HashMap::new()).expect("socket path");
            assert!(
                path.as_os_str().len() <= 103,
                "MCP socket path {} ({} bytes) must fit macOS 103-byte sun_path limit",
                path.display(),
                path.as_os_str().len()
            );
        }

        // Symlinked `mcp` subdirectory under runtime dir must fail closed.
        let rt_with_link = temp.path().join("rt-link");
        let outside = temp.path().join("outside");
        crate::storage::ensure_private_runtime_dir(&rt_with_link).expect("create rt-link");
        std::fs::create_dir(&outside).expect("create outside");
        std::os::unix::fs::symlink(&outside, rt_with_link.join("mcp")).expect("symlink mcp");
        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &rt_with_link);
            assert!(
                socket_path("test-mcp", &config, &HashMap::new()).is_err(),
                "symlinked mcp subdirectory must fail closed"
            );
        }

        // Overlong JCODE_RUNTIME_DIR produces a clear actionable sun_path error.
        let too_long_rt = temp.path().join("x".repeat(90));
        {
            let _rt = jcode_env::EnvVarGuard::set("JCODE_RUNTIME_DIR", &too_long_rt);
            let err = socket_path("test-mcp", &config, &HashMap::new())
                .expect_err("overlong socket path must fail pre-bind");
            assert!(
                err.to_string().contains("JCODE_RUNTIME_DIR"),
                "error should guide user to JCODE_RUNTIME_DIR: {err}"
            );
        }
    }
}

pub(super) enum Endpoint {
    Owner(Listener),
    Peer(UnixStream),
}

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
            && let Err(error) = fs::remove_file(&self.path)
        {
            crate::logging::debug(&format!("MCP: listener cleanup: {error}"));
        }
    }
}

fn socket_path(
    name: &str,
    config: &McpServerConfig,
    env: &HashMap<String, String>,
) -> Result<PathBuf> {
    // Sharing is an optimization. Never share across homes, working directories,
    // differing launch settings, or environments we cannot compare exactly.
    ensure!(
        !jcode_env::vars_os().any(|(k, v)| k.to_str().is_none() || v.to_str().is_none()),
        "non-Unicode MCP environment"
    );
    let home = crate::storage::jcode_dir()?.canonicalize()?;
    let cwd = std::env::current_dir()?;
    let env: BTreeMap<_, _> = env.iter().collect();
    let digest = Sha256::digest(serde_json::to_vec(&(
        name,
        home,
        cwd,
        &config.command,
        &config.args,
        &config.transport,
        crate::mcp::fingerprint_config(config),
        config.timeout_secs,
        env,
    ))?);
    let dir = crate::storage::resolve_runtime_dir().join("mcp");
    crate::storage::ensure_runtime_subdir(&dir).context("prepare private MCP runtime directory")?;
    // Keep the socket path short enough for macOS's 103-byte sun_path limit
    // under confstr(_CS_DARWIN_USER_TEMP_DIR)/jcode/mcp/<20-hex>.sock.
    let path = dir.join(format!("{}.sock", hex::encode(&digest[..10])));
    crate::storage::check_unix_socket_path_len(&path)?;
    Ok(path)
}

fn same_user(stream: &UnixStream) -> bool {
    stream
        .peer_cred()
        .is_ok_and(|cred| cred.uid() == jcode_sys::geteuid())
}

pub(super) async fn elect(
    name: &str,
    config: &McpServerConfig,
    env: &HashMap<String, String>,
) -> Result<Endpoint> {
    let path = socket_path(name, config, env)?;
    // Serialize only bind/probe, not initialization or tool calls. Binding
    // before spawn lets concurrent starters queue on the same listener.
    let dir =
        jcode_sys::open_dir_nofollow(path.parent().context("missing MCP runtime directory")?)?;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match dir.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        match UnixStream::connect(&path).await {
            Ok(stream) => {
                ensure!(same_user(&stream), "MCP owner mismatch");
                return Ok(Endpoint::Peer(stream));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
                let meta = fs::symlink_metadata(&path)?;
                ensure!(
                    meta.file_type().is_socket() && meta.uid() == jcode_sys::geteuid(),
                    "not a stale MCP socket"
                );
                fs::remove_file(&path)?;
            }
            Err(e) => return Err(e.into()),
        }
        let socket = UnixListener::bind(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        Ok(Endpoint::Owner(Listener {
            socket,
            path,
            identity: (meta.dev(), meta.ino()),
        }))
    })
    .await?
}

pub(super) struct Relay(JoinHandle<()>);

impl Drop for Relay {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Listener {
    pub(super) fn serve(self, handle: McpHandle, mut reader: JoinHandle<()>) -> Relay {
        Relay(tokio::spawn(async move {
            let mut peers = JoinSet::new();
            let permits = Arc::new(Semaphore::new(MAX_CALLS));
            loop {
                tokio::select! {
                    _ = &mut reader => break,
                    Some(_) = peers.join_next(), if !peers.is_empty() => {}
                    incoming = self.socket.accept(), if peers.len() < MAX_PEERS => {
                        let Ok((stream, _)) = incoming else { break };
                        if same_user(&stream) {
                            peers.spawn(serve_peer(stream, handle.clone(), permits.clone()));
                        }
                    }
                }
            }
            // Dropping the JoinSet disconnects peers on child EOF or shutdown.
        }))
    }
}

#[derive(Deserialize)]
struct Request {
    id: u64,
    method: String,
    params: Option<Value>,
}

async fn dispatch(handle: &McpHandle, request: Request) -> Result<Value> {
    match request.method.as_str() {
        "tools/list" => Ok(json!({"tools": handle.tools()})),
        "tools/call" => {
            let _active = crate::runtime_activity::global().try_enter_global()?;
            handle
                .request("tools/call", request.params)
                .await?
                .result
                .context("missing MCP tool result")
        }
        _ => anyhow::bail!("unsupported shared MCP method"),
    }
}

async fn serve_peer(stream: UnixStream, handle: McpHandle, permits: Arc<Semaphore>) -> Result<()> {
    let (read, write) = stream.into_split();
    let mut read = BufReader::new(read);
    let write = Arc::new(Mutex::new(write));
    let mut calls = JoinSet::new();
    loop {
        while let Some(done) = calls.try_join_next() {
            done??;
        }
        let mut line = Vec::new();
        let size = (&mut read)
            .take(MAX_REQUEST_BYTES + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if size == 0 {
            return Ok(());
        }
        ensure!(
            size as u64 <= MAX_REQUEST_BYTES && line.ends_with(b"\n"),
            "invalid MCP peer frame"
        );
        let request: Request = serde_json::from_slice(&line)?;
        let permit = permits.clone().acquire_owned().await?;
        let handle = handle.clone();
        let write = write.clone();
        calls.spawn(async move {
            let _permit = permit;
            let id = request.id;
            // The owner's handle supplies a unique wire id even when peers
            // concurrently submit the same id. Restore the peer id on return.
            let mut response = json!({"jsonrpc":"2.0", "id": id});
            match dispatch(&handle, request).await {
                Ok(result) => response["result"] = result,
                Err(error) => {
                    response["error"] = json!({"code": -32000, "message": error.to_string()})
                }
            };
            let mut data = serde_json::to_vec(&response)?;
            data.push(b'\n');
            let mut writer = write.lock().await;
            tokio::time::timeout(handle.request_timeout, writer.write_all(&data)).await??;
            Ok::<(), anyhow::Error>(())
        });
    }
}

impl McpClient {
    pub(super) async fn attach_peer(
        name: String,
        config: &McpServerConfig,
        stream: UnixStream,
    ) -> Result<Self> {
        let (read, write) = stream.into_split();
        let (handle, _, writer) = Self::stream_handle(&name, config, write, read);
        let client = Self {
            handle,
            backend: Backend::Peer(writer),
            relay: None,
        };
        client.refresh_tools().await?;
        Ok(client)
    }
}
