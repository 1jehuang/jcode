//! Per-connection API translation for a UI joining an existing native session.
//! The user's shared API listener can point to an entirely different daemon.

use crate::{ConnectOptions, Error, ErrorKind, JcodeClient, Result, Transport};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use tokio::io::DuplexStream;
use tokio::runtime::Runtime;
use tokio_util::io::SyncIoBridge;

// Share the I/O worker across windows, but don't pin a thread after the last
// panel closes (or the UI library is hot-reloaded).
fn bridge_runtime() -> Result<Arc<Runtime>> {
    static RUNTIME: Mutex<Weak<Runtime>> = Mutex::new(Weak::new());
    let mut pool = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(runtime) = pool.upgrade() {
        return Ok(runtime);
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("jcode-local-api")
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::LaunchFailed, error.to_string()))?;
    let runtime = Arc::new(runtime);
    *pool = Arc::downgrade(&runtime);
    Ok(runtime)
}

struct LocalBridge {
    stream: DuplexStream,
    runtime: Arc<Runtime>,
    task: tokio::task::AbortHandle,
}

impl Transport for LocalBridge {
    fn shutdown_handle(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        // The reader thread holds a client reference while waiting for EOF.
        // Interrupt its read on last-client drop, even if the daemon is idle.
        let task = self.task.clone();
        let runtime = self.runtime.clone();
        Some(Arc::new(move || {
            let _keep_alive = &runtime;
            task.abort();
        }))
    }

    fn split(self: Box<Self>) -> Result<(Box<dyn BufRead + Send>, Box<dyn Write + Send>)> {
        let (read, write) = tokio::io::split(self.stream);
        let handle = self.runtime.handle();
        Ok((
            Box::new(BufReader::new(SyncIoBridge::new_with_handle(
                read,
                handle.clone(),
            ))),
            Box::new(SyncIoBridge::new_with_handle(write, handle.clone())),
        ))
    }
}

impl JcodeClient {
    /// Connect only to `socket`, an already-running **native** daemon. Unlike
    /// `connect`, this never ensures a runtime or uses a shared API socket.
    /// Attachments require a live target on this daemon, not saved history.
    /// Each client owns its own translation state and no filesystem listener.
    pub fn connect_to_daemon(socket: &Path, mut options: ConnectOptions) -> Result<Self> {
        let runtime = bridge_runtime()?;
        let (stream, bridge) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(bridge);
        let task = runtime.spawn(jcode_harness_api_server::run_live_bridge_stream(
            read,
            write,
            socket.to_owned(),
        ));
        options.socket_path = Some(socket.to_owned());
        Self::connect_with(
            Box::new(LocalBridge {
                stream,
                runtime,
                task: task.abort_handle(),
            }),
            options,
        )
        .map_err(|error| {
            if error.kind == ErrorKind::Disconnected {
                Error::new(
                    ErrorKind::ConnectFailed,
                    format!(
                        "Could not reach the session daemon at {}: {error}",
                        socket.display()
                    ),
                )
            } else {
                error
            }
        })
    }
}
