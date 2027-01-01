//! Worker side of the remote execution seam: serve tool calls, hooks and env
//! probes inside the execution environment.

use super::*;
use tokio::net::TcpStream;
use tokio::time::{Duration, Instant};
use tokio_util::either::Either;
use tokio_util::sync::CancellationToken;

#[path = "worker/share.rs"]
mod share;
#[cfg(target_os = "linux")]
pub use share::laptop;
pub use share::share_mobile_device;
#[cfg(test)]
pub(crate) use share::{TestOwner, serve_test_share};

/// Retirement stops admission on a same-binding turn rotation or clean input
/// EOF. Revocation still drops the whole task, including its writer.
#[derive(Default)]
pub(crate) struct WorkerLifecycle {
    pub(crate) ready: Option<oneshot::Sender<()>>,
    pub(crate) retire: CancellationToken,
    pub(crate) images: Option<Arc<ReceiptImages>>,
    pub(crate) jobs: Option<Arc<InferenceJobs>>,
    pub(crate) prepared: Option<WorkerTransport>,
    /// Only a verified replacement targets an active turn. Do not admit RPCs
    /// until the local owner accepts this socket after the upgrade.
    pub(crate) recovery: Option<(String, oneshot::Receiver<()>)>,
}

/// Serve tool calls from `reader`, answering on `writer`, until EOF.
///
/// This unbound command transport cannot handle inference or video requests.
pub async fn run_worker<R, W>(reader: R, writer: W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_worker_inner(reader, writer, true).await
}

pub(super) async fn run_worker_inner<R, W>(
    reader: R,
    writer: W,
    set_global_worker_mode: bool,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_worker_bound(
        reader,
        writer,
        set_global_worker_mode,
        None,
        WorkerLifecycle::default(),
    )
    .await
}

/// Run a routed call so Alt+B/Ctrl+B can hand it off to the background.
///
/// For hosted (serverless) sessions the agent loop lives in the gateway, so
/// the local agent never registers the call it is "awaiting". Without this,
/// the server answered every background request with "No running tool to
/// move to background" while e.g. a long `bg wait` blocked the turn.
async fn execute_backgroundable(
    registry: &Registry,
    name: String,
    input: serde_json::Value,
    ctx: ToolContext,
) -> Result<ToolOutput> {
    let session_id = ctx.session_id.clone();
    let Some(signal) = crate::server::background_tool_signal_for_session(&session_id) else {
        return registry.execute_local(&name, input, ctx).await;
    };
    let display_name = input
        .get("intent")
        .and_then(|v| v.as_str())
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .map(|s| crate::util::truncate_str(&s, 28).to_string());
    let call_id = ctx.tool_call_id.clone();
    let registry = registry.clone();
    let tool_name = name.clone();
    let work = tokio::spawn(async move { registry.execute_local(&tool_name, input, ctx).await });
    // Aborting the outer call (gateway Cancel, disconnect) must still stop
    // foreground work. Disarmed once the work is adopted by the background.
    struct AbortGuard(Option<tokio::task::AbortHandle>);
    impl Drop for AbortGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let mut guard = AbortGuard(Some(work.abort_handle()));
    let mut work = work;
    signal.reset();
    let running = crate::running_tool_registry::register(&session_id, &call_id, &name);
    let result = tokio::select! {
        biased;
        res = &mut work => res.map_err(|e| anyhow::anyhow!("Tool task panicked: {e}"))?,
        _ = signal.notified() => {
            drop(running);
            guard.0 = None;
            signal.reset();
            let info = crate::background::global()
                .adopt_with_options(&name, display_name, &session_id, true, false, work)
                .await;
            return Ok(ToolOutput::new(format!(
                "Tool '{}' was moved to background by user request (task_id: {}).\n\n{}",
                name,
                info.task_id,
                crate::tool::BACKGROUND_WAIT_GUIDANCE
            )).with_metadata(serde_json::json!({"background": true, "task_id": info.task_id})));
        }
    };
    drop(running);
    guard.0 = None;
    result
}

pub(super) async fn run_worker_bound<R, W>(
    reader: R,
    writer: W,
    set_global_worker_mode: bool,
    binding: Option<(String, Option<PathBuf>)>,
    lifecycle: WorkerLifecycle,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    if set_global_worker_mode {
        WORKER_MODE.store(true, Ordering::Relaxed);
    }
    serve_worker(reader, writer, binding, lifecycle, None, Wire::Json).await
}

async fn serve_worker<R, W>(
    reader: R,
    writer: W,
    binding: Option<(String, Option<PathBuf>)>,
    lifecycle: WorkerLifecycle,
    device: Option<share::Access<'_>>,
    mut wire: Wire,
) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let registry = Registry::new(Arc::new(NoModel)).await;
    let (results, outgoing) = mpsc::unbounded_channel::<Frame>();
    let mut write_task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
        transport::write_frames(writer, outgoing, wire),
    ));
    let mut stdio_startup = binding.is_none() && device.is_none();
    let mut tasks = tokio::task::JoinSet::<u64>::new();
    let mut seen = std::collections::HashSet::new();
    let callbacks = worker_callbacks::ReturnPaths::default();
    if let Some(ready) = lifecycle.ready {
        ready
            .send(())
            .map_err(|()| anyhow::anyhow!("worker startup cancelled"))?;
    }
    let rejoining = lifecycle.recovery.is_some();
    if let Some((_, accepted)) = lifecycle.recovery {
        accepted.await.context("worker recovery cancelled")?;
    }
    let mut connection = inference_jobs::Connection(
        lifecycle
            .jobs
            .filter(|_| binding.is_some() && device.is_none()),
    );
    let mut running: HashMap<u64, (tokio::task::AbortHandle, Option<Instant>)> = HashMap::new();
    let mut reader = BufReader::new(reader);
    let mut draining = false;
    let mut terminal_flush: Option<Instant> = None;
    let mut deadline = std::pin::pin!(tokio::time::sleep(TOOL_REPLY_TIMEOUT));
    let flush_by = 'serve: loop {
        // Pin across task completions. Recreating a partially read frame here
        // could discard its prefix or accidentally accept a different request.
        let mut next = std::pin::pin!(wire.read(&mut reader));
        let frame = loop {
            if draining && tasks.is_empty() {
                let limit = deadline.deadline();
                break 'serve terminal_flush.unwrap_or(limit).max(limit);
            }
            tokio::select! {
                biased;
                _ = lifecycle.retire.cancelled(), if !draining => {
                    draining = true;
                    deadline.as_mut().reset(Instant::now() + TOOL_REPLY_TIMEOUT);
                }
                _ = &mut deadline, if draining => {
                    // Recheck at the cutoff, not on rotation. A Bash that has
                    // since settled or been cancelled grants no extra time.
                    let Some(until) = running.values()
                        .filter(|(task, _)| !task.is_finished())
                        .filter_map(|(_, limit)| *limit)
                        .max().filter(|limit| *limit > Instant::now()) else {
                        anyhow::bail!("execution worker drain timed out");
                    };
                    // Close callback waiters through their normal InferEnd
                    // error path. Nothing else inherits the Bash extension.
                    let expired_callbacks = callbacks.expire();
                    for (id, (task, terminal)) in &running {
                        if terminal.is_none() && !expired_callbacks.contains(id) {
                            task.abort();
                        }
                    }
                    deadline.as_mut().reset(until);
                }
                result = &mut write_task => {
                    let result = result.context("execution worker writer task failed")?;
                    if result.as_ref().is_err_and(transport::link_error) && !draining {
                        connection.lost();
                    }
                    result?;
                    anyhow::bail!("execution worker writer disconnected");
                }
                Some(result) = tasks.join_next(), if !tasks.is_empty() => match result {
                    Ok(id) => {
                        if let Some((_, Some(limit))) = running.remove(&id) && draining {
                            // A joined task has queued its receipt, not written it.
                            terminal_flush = Some(limit.min(Instant::now() + transport::WRITE_LIMIT));
                        }
                    }
                    Err(err) if err.is_cancelled() => {}
                    Err(err) => return Err(err).context("execution worker request task failed"),
                },
                frame = &mut next => {
                    if !draining && (matches!(frame, Ok(None)) || frame.as_ref().is_err_and(transport::link_error)) {
                        connection.lost();
                    }
                    break frame?;
                },
            }
        };
        let Some(frame) = frame else {
            // The owner must not reuse this worker while its writer drains.
            lifecycle.retire.cancel();
            // Ordinary shared calls die with this socket. Negotiated owner
            // Bash jobs are separately supervised by the live enrollment.
            if device.is_some() {
                return Ok(());
            }
            // A clean input half-close does not invalidate already queued
            // replies. Never wait for new work or extend a rotation deadline.
            let limit = tokio::time::Instant::now() + transport::WRITE_LIMIT;
            break if draining {
                limit.min(deadline.deadline())
            } else {
                limit
            };
        };
        // Check the *original* frame before binding substitutions, callbacks,
        // probes or task creation. New RPC kinds are denied by default.
        let can_upgrade = std::mem::take(&mut stdio_startup);
        if let Some(access) = &device {
            access.admit(&frame)?;
        }
        if let Some(id) = frame.request_id() {
            // Check at admission too: retirement can race a ready frame. Only
            // cancels and inference receipts for existing RPCs may still pass.
            if lifecycle.retire.is_cancelled() {
                continue;
            }
            // IDs may arrive out of order under parallel dispatch. Retain the
            // ledger after completion and cancellation, not just while running.
            anyhow::ensure!(
                id != 0 && seen.len() < 1_000_000 && seen.insert(id),
                "duplicate or invalid worker request ID"
            );
        }
        match frame {
            Frame::Call {
                id,
                name,
                input,
                session_id,
                message_id,
                tool_call_id,
                working_dir,
                bash_terminal_v1,
            } => {
                let session_bound = working_dir.is_none()
                    && binding
                        .as_ref()
                        .is_some_and(|(bound, _)| bound == &session_id);
                // Swarm children share this socket, not their parent's transcript.
                let images = lifecycle
                    .images
                    .as_ref()
                    .filter(|_| {
                        name == "read"
                            && binding.as_ref().is_some_and(|(bound, _)| {
                                bound == &session_id
                                    || session_id
                                        .split_once("::")
                                        .is_some_and(|(_, sid)| sid == bound)
                            })
                    })
                    .cloned();
                let (session_id, working_dir) =
                    binding.clone().unwrap_or((session_id, working_dir));
                let shared = device.is_some();
                let record = device
                    .as_ref()
                    .filter(|_| name == "bash")
                    .and_then(|access| access.recorder(&session_id));
                let owner_job = device
                    .as_ref()
                    .filter(|_| record.is_some())
                    .map(|access| (access, session_id.clone()));
                let terminal = bash_terminal_v1
                    .filter(|ms| {
                        crate::tool::bash::TERMINAL_SUPPORTED
                            && binding.is_some()
                            && !shared
                            && name == "bash"
                            && input.get("run_in_background").and_then(Value::as_bool) != Some(true)
                            && (1..=crate::tool::bash::MAX_TERMINAL_TIMEOUT_MS).contains(ms)
                    })
                    .map(|ms| (ms, Instant::now() + Duration::from_millis(ms)));
                let results = results.clone();
                let registry = registry.clone();
                let work = async move {
                    let outcome = if bash_terminal_v1.is_some() && terminal.is_none() {
                        Err(anyhow::anyhow!(
                            "Invalid terminal Bash request; tool not started"
                        ))
                    } else if name == video::METHOD {
                        video::sample_on_worker(session_bound, input).await
                    } else if name == speech::METHOD && session_bound {
                        crate::tool::sdk::execute_jarvis_speech(&session_id, input).await
                    } else if ROUTED.contains(&name.as_str()) {
                        let ctx = ToolContext {
                            session_id,
                            message_id,
                            tool_call_id,
                            working_dir,
                            stdin_request_tx: None,
                            graceful_shutdown_signal: None,
                            execution_mode: ToolExecutionMode::AgentTurn,
                        };
                        let call_id = images.as_ref().map(|_| ctx.tool_call_id.clone());
                        let result = if shared {
                            crate::tool::bash::SHARED_DEVICE_CALL
                                .scope((), registry.execute_local(&name, input, ctx))
                                .await
                        } else if let Some((ms, deadline)) = terminal {
                            // Only the gateway can adopt this call. Bound even
                            // pre-launch waits, allowing time to reap on expiry.
                            let work = crate::tool::bash::TERMINAL_CALL
                                .scope((ms, deadline), registry.execute_local(&name, input, ctx));
                            match tokio::time::timeout_at(deadline + Duration::from_secs(10), work).await {
                                Ok(result) => result,
                                Err(_) => Ok(ToolOutput::new(
                                    "Bash outcome unconfirmed. Check for partial effects and do not replay."
                                ).with_metadata(serde_json::json!({"bash_outcome_unknown": true, "exit_code": null}))),
                            }
                        } else {
                            execute_backgroundable(&registry, name.clone(), input, ctx).await
                        };
                        if let (Some(images), Some(id), Ok(output)) = (images, call_id, &result) {
                            images.remember(id, output);
                        }
                        result
                    } else {
                        Err(anyhow::anyhow!(
                            "tool `{name}` does not run in the execution environment"
                        ))
                    };
                    let frame = match outcome {
                        Ok(output) => Frame::Result {
                            id,
                            output: output.output,
                            title: output.title,
                            metadata: output.metadata,
                            images: output
                                .images
                                .into_iter()
                                .map(|image| WireImage {
                                    media_type: image.media_type,
                                    data: image.data,
                                    label: image.label,
                                })
                                .collect(),
                            error: None,
                        },
                        Err(error) => Frame::Result {
                            id,
                            output: String::new(),
                            title: None,
                            metadata: None,
                            images: Vec::new(),
                            error: Some(format!("{error:#}")),
                        },
                    };
                    // Save a completed result before handing it to the writer:
                    // even a successful flush does not mean the peer received it.
                    if let Some(record) = record {
                        record(&frame);
                    }
                    if results.send(frame).is_err() {
                        crate::logging::debug(&format!(
                            "Execution worker output closed for call {id}"
                        ));
                    }
                    id
                };
                let work = if let Some((access, session)) = owner_job {
                    match access.start(id, &session, work) {
                        Ok(()) => continue,
                        Err(unstarted) => unstarted,
                    }
                } else {
                    work
                };
                let task = tasks.spawn(work);
                let drain_by = terminal.map(|(_, deadline)| {
                    deadline + transport::WRITE_LIMIT + Duration::from_secs(15)
                });
                running.insert(id, (task, drain_by));
            }
            Frame::Infer {
                id,
                binding: capability,
                messages,
                tools,
                system,
                callback_v1,
            } => {
                let jobs = if callback_v1.is_some_and(|mode| mode.job_v1) {
                    Some(connection.0.as_ref().context("inference job not offered")?)
                } else {
                    None
                };
                let paths = if jobs.is_some() {
                    worker_callbacks::ReturnPaths::default()
                } else {
                    callbacks.clone()
                };
                let callbacks = paths.clone();
                let output = match jobs {
                    Some(pool) => inference_jobs::Output::Job(Arc::downgrade(pool), id),
                    None => inference_jobs::Output::Direct(results.clone()),
                };
                // Claim the coordinator generation in frame order, not in task
                // scheduling order. Even a cancelled, unpolled root starts empty.
                let bound = match &binding {
                    Some((session, _)) if !capability.trim().is_empty() => {
                        crate::serverless_client::bound_inference_provider(
                            &capability,
                            session,
                            callback_v1.is_some_and(|mode| mode.coordinator),
                        )
                    }
                    _ => Err(anyhow::anyhow!("inference requires a bound reverse worker")),
                };
                let work = async move {
                    let result: Result<_> = async {
                        let (provider, observer) = bound?;
                        if let Some(mode) = callback_v1 {
                            anyhow::ensure!(
                                mode.owns_loop == provider.owns_agent_loop()
                                    && mode.handles_tools == provider.handles_tools_internally(),
                                "worker provider ownership changed before inference"
                            );
                        } else {
                            anyhow::ensure!(
                                !provider.handles_tools_internally() || provider.owns_agent_loop(),
                                "worker native callbacks require an upgraded gateway"
                            );
                        }
                        let outbound =
                            crate::message::video::for_provider(&messages, provider.as_ref())?;
                        let stream = provider.complete(&outbound, &tools, &system, None).await?;
                        // Only observe the bound provider's own stream, never a gateway receipt.
                        let observe = observer.observe(provider.as_ref());
                        let stream = Box::pin(futures::StreamExt::inspect(stream, observe));
                        callbacks
                            .forward(id, provider.as_ref(), callback_v1, stream, &output)
                            .await?;
                        Ok(observer)
                    }
                    .await;
                    let send_end = |error| output.send(Frame::InferEnd { id, error }).is_ok();
                    let sent = match result {
                        Ok(observer) => observer.finish(|| send_end(None)),
                        Err(error) => send_end(Some(format!("{error:#}"))),
                    };
                    if !sent {
                        crate::logging::debug("Inference writer closed before completion");
                    }
                    id
                };
                if let Some(pool) = jobs {
                    let (session, _) = binding.as_ref().context("unbound inference job")?;
                    let lifetime =
                        crate::serverless_client::inference_lifetime(&capability, session)
                            .context("inference binding is no longer live")?;
                    pool.start(id, &results, paths, async move {
                        tokio::select! {
                            biased;
                            _ = lifetime.cancelled() => id,
                            result = work => result,
                        }
                    })?;
                } else {
                    running.insert(id, (tasks.spawn(work), None));
                }
            }
            Frame::InferResume {
                id,
                through,
                answer,
            } => {
                anyhow::ensure!(rejoining, "inference join on a fresh connection");
                connection
                    .0
                    .as_ref()
                    .context("inference join not offered")?
                    .resume(id, through, answer, &results)?;
            }
            Frame::InferAck {
                id,
                through,
                answer,
            } => {
                connection
                    .0
                    .as_ref()
                    .context("inference acknowledgement not offered")?
                    .acknowledge(id, through, answer)?;
            }
            Frame::Cancel { id } => {
                if let Some(pool) = &connection.0 {
                    pool.cancel(id);
                }
                if let Some(access) = &device {
                    access.cancel(id);
                }
                if let Some((task, _)) = running.remove(&id) {
                    task.abort();
                }
                callbacks.cancel(id);
            }
            Frame::DeviceRevoke => {
                device
                    .as_ref()
                    .context("revocation outside device share")?
                    .revoke();
                return Ok(());
            }
            Frame::ReceiptCancel { id, session_id } => {
                device
                    .as_ref()
                    .context("receipt cancellation outside owner share")?
                    .cancel_previous(id, &session_id);
            }
            Frame::ReceiptLookup { id, session_id } => {
                let access = device
                    .as_ref()
                    .context("receipt lookup outside owner share")?;
                let response = access.lookup(id, session_id);
                let results = results.clone();
                let task = tasks.spawn(async move {
                    let _ = results.send(response.await);
                    id
                });
                running.insert(id, (task, None));
            }
            Frame::EnvPing { id } => {
                if results.send(Frame::EnvPong { id }).is_err() {
                    anyhow::bail!("execution worker writer disconnected");
                }
            }
            Frame::EnvResources { id, .. } => {
                // The caller cannot supply paths or commands. Use only the
                // binding chosen locally at startup, including on a share.
                let dir = device
                    .as_ref()
                    .map(share::Access::directory)
                    .or_else(|| binding.as_ref().and_then(|(_, dir)| dir.clone()));
                let results = results.clone();
                let task = tasks.spawn(async move {
                    let resources = resources::snapshot(dir).await;
                    let _ = results.send(Frame::EnvResourcesInfo { id, resources });
                    id
                });
                running.insert(id, (task, None));
            }
            Frame::ProbeEnv {
                id,
                health_only: true,
                ..
            } => {
                // An idle-link check must not depend on the checkout, git or
                // an unresponsive mounted filesystem.
                let info = WorkerEnvInfo {
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                    hostname: None,
                    working_dir: None,
                    git_branch: None,
                };
                if results
                    .send(Frame::EnvInfo {
                        id,
                        info,
                        status_v1: false,
                        wire_form_v1_ack: false,
                    })
                    .is_err()
                {
                    anyhow::bail!("execution worker writer disconnected");
                }
            }
            Frame::ProbeEnv {
                id,
                working_dir,
                wire_form_v1: true,
                health_only: false,
            } if can_upgrade => {
                // Serialize this one startup exchange. The ID is already in
                // `seen`, and no other response can get ahead of the JSON ACK.
                let info =
                    tokio::time::timeout(Duration::from_secs(15), collect_worker_env(working_dir))
                        .await?;
                results
                    .send(Frame::EnvInfo {
                        id,
                        info,
                        status_v1: true,
                        wire_form_v1_ack: true,
                    })
                    .map_err(|_| anyhow::anyhow!("execution worker writer disconnected"))?;
                wire = Wire::FormV1;
            }
            Frame::ProbeEnv {
                id, working_dir, ..
            } => {
                let results = results.clone();
                let working_dir = binding
                    .as_ref()
                    .map(|(_, dir)| dir.clone())
                    .unwrap_or(working_dir);
                let task = tasks.spawn(async move {
                    let info = collect_worker_env(working_dir).await;
                    if results
                        .send(Frame::EnvInfo {
                            id,
                            info,
                            status_v1: true,
                            wire_form_v1_ack: false,
                        })
                        .is_err()
                    {
                        crate::logging::debug("Remote event receiver disconnected before delivery");
                    }
                    id
                });
                running.insert(id, (task, None));
            }
            Frame::RunHook {
                id,
                command,
                stdin_json,
                working_dir,
                timeout_ms,
            } => {
                let working_dir = binding
                    .as_ref()
                    .map(|(_, dir)| dir.clone())
                    .unwrap_or(working_dir);
                let results = results.clone();
                let task = tasks.spawn(async move {
                    let outcome =
                        execute_worker_hook(&command, &stdin_json, working_dir, timeout_ms).await;
                    if results.send(Frame::HookResult { id, outcome }).is_err() {
                        crate::logging::debug("Remote event receiver disconnected before delivery");
                    }
                    id
                });
                running.insert(id, (task, None));
            }
            Frame::InferReceipt {
                id,
                request_id,
                content,
                is_error,
            } => {
                callbacks.deliver(id, request_id, content, is_error)?;
            }
            _ => anyhow::bail!("unexpected reply on worker request channel"),
        }
    };
    // Joining a request only means its reply was queued. Abort unfinished
    // work on EOF, then flush the original socket. Protocol errors and owner
    // cancellation still drop both tasks and writer without draining.
    drop(tasks);
    drop(results);
    tokio::time::timeout_at(flush_by, write_task)
        .await
        .context("execution worker drain timed out")?
        .context("execution worker writer task failed")?
}

pub(super) async fn collect_worker_env(working_dir: Option<PathBuf>) -> WorkerEnvInfo {
    let dir = working_dir.or_else(|| match std::env::current_dir() {
        Ok(dir) => Some(dir),
        Err(error) => {
            crate::logging::warn(&format!("Could not determine worker directory: {error}"));
            None
        }
    });
    let hostname = match jcode_env::var("HOSTNAME") {
        Ok(name) if !name.trim().is_empty() => Some(name),
        Err(error) if !matches!(error, std::env::VarError::NotPresent) => {
            crate::logging::warn(&format!("Invalid worker HOSTNAME: {error}"));
            None
        }
        _ => match std::fs::read_to_string("/etc/hostname") {
            Ok(name) => Some(name.trim().to_string()).filter(|name| !name.is_empty()),
            Err(error) => {
                crate::logging::debug(&format!("Worker hostname file unavailable: {error}"));
                None
            }
        },
    };
    let git_branch = if let Some(ref dir) = dir {
        match jcode_env::tokio_command("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(dir)
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
                    .filter(|branch| !branch.is_empty())
            }
            Ok(output) => {
                crate::logging::debug(&format!(
                    "Worker directory has no git branch: {}",
                    output.status
                ));
                None
            }
            Err(error) => {
                crate::logging::debug(&format!("Worker git probe failed: {error}"));
                None
            }
        }
    } else {
        None
    };
    WorkerEnvInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hostname,
        working_dir: dir,
        git_branch,
    }
}

// The caller keeps the leader unreaped until output is drained, so its PID
// cannot be recycled while this guard can still signal the group.
#[cfg(unix)]
pub(in crate::tool) struct RequestGroup(pub(in crate::tool) Option<tokio::process::Child>);

#[cfg(unix)]
impl Drop for RequestGroup {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take()
            && let Some(id) = child.id()
        {
            if let Err(error) = jcode_sys::kill_group(id as i32, libc::SIGKILL)
                && error.raw_os_error() != Some(libc::ESRCH)
            {
                crate::logging::warn("Could not terminate remote process group");
                if let Err(error) = child.start_kill()
                    && error.raw_os_error() != Some(libc::ESRCH)
                {
                    crate::logging::warn("Could not terminate remote process leader");
                }
            }
            // Aborting the request drops its future. Keep an explicit waiter:
            // Tokio orphan cleanup need not run while a peer hook stays live.
            tokio::spawn(async move {
                if child.wait().await.is_err() {
                    crate::logging::warn("Could not reap remote process");
                }
            });
        }
    }
}

pub(super) async fn execute_worker_hook(
    command: &str,
    stdin_json: &str,
    working_dir: Option<PathBuf>,
    timeout_ms: u64,
) -> RemoteHookOutcome {
    let mut cmd = jcode_env::tokio_command("sh");
    cmd.arg("-c")
        .arg(command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let Ok(child) = cmd.spawn() else {
        return RemoteHookOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("failed to spawn hook command `{command}`"),
            timed_out: false,
        };
    };
    #[cfg(unix)]
    let mut group = RequestGroup(Some(child));
    #[cfg(not(unix))]
    let mut child = child;
    let timeout =
        std::time::Duration::from_millis(timeout_ms.clamp(100, BACKGROUND_COMMAND_TIMEOUT_MS));
    let complete = async {
        use tokio::io::AsyncReadExt;
        #[cfg(unix)]
        let child = group.0.as_mut().context("hook child unavailable")?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut out = child.stdout.take().context("hook stdout unavailable")?;
        let mut err = child.stderr.take().context("hook stderr unavailable")?;
        let stdin = child.stdin.take();
        let input = async move {
            if let Some(mut stdin) = stdin {
                stdin.write_all(stdin_json.as_bytes()).await?;
                stdin.shutdown().await?;
            }
            Ok::<_, std::io::Error>(())
        };
        tokio::try_join!(
            async { input.await.context("failed to write hook input") },
            async {
                out.read_to_end(&mut stdout)
                    .await
                    .context("read hook stdout")
            },
            async {
                err.read_to_end(&mut stderr)
                    .await
                    .context("read hook stderr")
            },
        )?;
        let status = child.wait().await?;
        Ok::<_, anyhow::Error>(RemoteHookOutcome {
            exit_code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            timed_out: false,
        })
    };
    match tokio::time::timeout(timeout, complete).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => RemoteHookOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("hook execution failed: {err:#}"),
            timed_out: false,
        },
        Err(_) => RemoteHookOutcome {
            exit_code: 124,
            stdout: String::new(),
            stderr: format!("hook timed out after {}ms", timeout.as_millis()),
            timed_out: true,
        },
    }
}

/// `jcode server exec-worker`: the worker over this process's stdin/stdout.
/// Connect outbound from a local machine (even behind NAT) to a remote
/// `ServerlessGateway` at `gateway_addr` and serve workspace tools for
/// `session_id` over the upgraded TCP stream.
pub async fn connect_worker_to_gateway(
    gateway_addr: &str,
    session_id: &str,
    grant: &str,
    working_dir: Option<&std::path::Path>,
) -> Result<()> {
    connect_worker_to_gateway_ready(
        gateway_addr,
        session_id,
        grant,
        working_dir,
        uuid::Uuid::new_v4(),
        None,
    )
    .await
}

/// Like `connect_worker_to_gateway`, notifying only after upgrade and tool initialization.
/// Dropping the returned future cancels the connection and all worker-owned tasks.
pub async fn connect_worker_to_gateway_ready(
    gateway_addr: &str,
    session_id: &str,
    grant: &str,
    working_dir: Option<&std::path::Path>,
    client_env: uuid::Uuid,
    ready: Option<oneshot::Sender<()>>,
) -> Result<()> {
    connect_worker_to_gateway_controlled(
        gateway_addr,
        session_id,
        grant,
        working_dir,
        client_env,
        WorkerLifecycle {
            ready,
            ..Default::default()
        },
    )
    .await
}

pub(crate) async fn connect_worker_to_gateway_controlled(
    gateway_addr: &str,
    session_id: &str,
    grant: &str,
    working_dir: Option<&std::path::Path>,
    client_env: uuid::Uuid,
    mut lifecycle: WorkerLifecycle,
) -> Result<()> {
    use futures::FutureExt;
    use tokio::io::AsyncReadExt;

    if session_id.is_empty()
        || !session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        anyhow::bail!("invalid execution worker session id");
    }
    if grant.contains(['\r', '\n'])
        || working_dir.is_some_and(|dir| dir.to_string_lossy().contains(['\r', '\n']))
        || lifecycle
            .recovery
            .as_ref()
            .is_some_and(|(id, _)| !jcode_serverless::gateway::valid_session_id(id))
    {
        anyhow::bail!("invalid execution worker upgrade header");
    }
    // An idle gateway owes us no application bytes before the upgrade. A
    // ready read (data, EOF or error) disqualifies the socket without waiting.
    let transport = if let Some(mut prepared) = lifecycle.prepared.take()
        && lifecycle.recovery.is_none()
        && prepared.gateway == gateway_addr
        && prepared.stream.read(&mut [0]).now_or_never().is_none()
    {
        prepared
    } else {
        WorkerTransport::connect(gateway_addr).await?
    };
    upgrade_and_serve_ready(
        transport.stream,
        &transport.host_header,
        session_id,
        grant,
        working_dir,
        client_env,
        lifecycle,
    )
    .await
}

/// Only TCP and, for HTTPS, verified TLS. No worker registration or authority
/// is sent until the caller claims this connection for an upgrade.
pub(crate) struct WorkerTransport {
    gateway: String,
    host_header: String,
    stream: Either<TcpStream, Box<tokio_rustls::client::TlsStream<TcpStream>>>,
}

impl WorkerTransport {
    pub(crate) async fn connect(gateway_addr: &str) -> Result<Self> {
        let (tls, rest) = if let Some(rest) = gateway_addr.strip_prefix("https://") {
            (true, rest)
        } else {
            (
                false,
                gateway_addr.strip_prefix("http://").unwrap_or(gateway_addr),
            )
        };
        let host_port = rest.split('/').next().unwrap_or(rest).trim_end_matches('/');
        let (host, addr) = match host_port.rsplit_once(':') {
            Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), host_port.to_string()),
            _ => (
                host_port.to_string(),
                format!("{host_port}:{}", if tls { 443 } else { 80 }),
            ),
        };
        let tcp = TcpStream::connect(&addr)
            .await
            .with_context(|| format!("could not connect to serverless gateway at {addr}"))?;
        if let Err(error) = tcp.set_nodelay(true) {
            crate::logging::warn(&format!("serverless worker: TCP_NODELAY failed: {error}"));
        }
        // Keep NAT and proxies from silently dropping an idle worker link.
        let sock = socket2::SockRef::from(&tcp);
        let keepalive = socket2::TcpKeepalive::new()
            .with_time(std::time::Duration::from_secs(30))
            .with_interval(std::time::Duration::from_secs(10));
        if let Err(error) = sock.set_tcp_keepalive(&keepalive) {
            crate::logging::debug(&format!("worker keepalive not set: {error}"));
        }
        let (host_header, stream) = if tls {
            let mut roots = tokio_rustls::rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let mut config = tokio_rustls::rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            // HTTP Upgrade only exists in HTTP/1.1.
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
            let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.clone())
                .context("invalid gateway host name")?;
            let stream = connector
                .connect(name, tcp)
                .await
                .with_context(|| format!("TLS handshake with {host} failed"))?;
            (host, Either::Right(Box::new(stream)))
        } else {
            (addr, Either::Left(tcp))
        };
        Ok(Self {
            gateway: gateway_addr.to_owned(),
            host_header,
            stream,
        })
    }
}

async fn upgrade_and_serve_ready<S>(
    mut stream: S,
    host_header: &str,
    session_id: &str,
    grant: &str,
    working_dir: Option<&std::path::Path>,
    client_env: uuid::Uuid,
    lifecycle: WorkerLifecycle,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let addr = host_header;
    // Only the on-demand application worker signals readiness. The standalone
    // CLI retries on EOF, so it must never advertise idle-close support.
    let idle = if lifecycle.ready.is_some() {
        format!(",{}", jcode_serverless::gateway::CAP_IDLE_CLOSE_V1)
    } else {
        String::new()
    };
    let jobs = lifecycle
        .jobs
        .as_ref()
        .map(|jobs| {
            format!(
                ",{}:{}",
                jcode_serverless::gateway::CAP_INFERENCE_JOBS_V1,
                jobs.pin
            )
        })
        .unwrap_or_default();
    // Only offer group cancellation on platforms where we can enforce it.
    let terminal = if crate::tool::bash::TERMINAL_SUPPORTED {
        format!(",{}", jcode_serverless::gateway::CAP_BASH_TERMINAL_V1)
    } else {
        String::new()
    };
    let mut req = format!(
        "POST /v1/sessions/{session_id}/worker HTTP/1.1\r\nHost: {addr}\r\n{}: {grant}\r\n{}: {},{},{},{},{},{}{idle}{terminal}{jobs}\r\nUpgrade: {}\r\nConnection: Upgrade\r\n",
        jcode_serverless::auth_proxy::GRANT_HEADER,
        jcode_serverless::gateway::CAPABILITIES_HEADER,
        jcode_serverless::gateway::CAP_EXEC_WORKER_V1,
        jcode_serverless::gateway::CAP_OUTPUT_CHUNK_V1,
        jcode_serverless::gateway::CAP_PROBE_ENV_V1,
        jcode_serverless::gateway::CAP_RUN_HOOK_V1,
        jcode_serverless::gateway::CAP_ENV_STATUS_V1,
        jcode_serverless::gateway::CAP_WORKER_WIRE_V1,
        jcode_serverless::gateway::WORKER_UPGRADE_PROTOCOL,
    );
    req.push_str(&format!(
        "{}: {client_env}\r\n",
        jcode_serverless::gateway::CLIENT_ENV_HEADER
    ));
    if let Some((turn_id, _)) = &lifecycle.recovery {
        req.push_str(&format!(
            "{}: {turn_id}\r\n",
            jcode_serverless::gateway::TURN_ID_HEADER
        ));
    }
    let env_name = worker_env_name();
    if let Some(name) = env_name
        .map(|n| sanitize_env_name(&n))
        .filter(|n| !n.is_empty())
    {
        req.push_str(&format!(
            "{}: {name}\r\n",
            jcode_serverless::gateway::ENV_NAME_HEADER
        ));
    }
    if let Some(dir) = working_dir {
        req.push_str(&format!(
            "{}: {}\r\n",
            jcode_serverless::gateway::WORKDIR_HEADER,
            dir.display()
        ));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if reader.read_line(&mut status_line).await? == 0 {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    let mut status = status_line.split_whitespace();
    let (version, code) = (status.next(), status.next());
    if (version, code) != (Some("HTTP/1.1"), Some("101")) {
        if version == Some("HTTP/1.1")
            && let Some(code) = code
            && crate::network_retry::transient_gateway_status(
                code.parse().context("invalid worker upgrade status code")?,
            )
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "gateway temporarily unavailable for worker upgrade",
            )
            .into());
        }
        anyhow::bail!("gateway rejected worker upgrade: {}", status_line.trim());
    }
    let mut wire = Wire::Json;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "worker upgrade ended before headers completed",
            )
            .into());
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case(jcode_serverless::gateway::WorkerCapabilities::WIRE_HEADER)
        {
            wire.acknowledge(value.trim_ascii().as_bytes())?;
        }
    }
    // Preserve protocol bytes that arrived in the same packet as the headers.
    let (read_half, write_half) = tokio::io::split(reader);
    serve_worker(
        read_half,
        write_half,
        Some((
            session_id.to_string(),
            working_dir.map(std::path::Path::to_path_buf),
        )),
        lifecycle,
        None,
        wire,
    )
    .await
}

/// Environment name to announce: `JCODE_EXEC_ENV_NAME`, else the hostname.
pub(super) fn worker_env_name() -> Option<String> {
    let non_empty = |v: String| Some(v.trim().to_string()).filter(|v| !v.is_empty());
    if let Ok(name) = jcode_env::var(ENV_NAME_ENV)
        && let Some(name) = non_empty(name)
    {
        return Some(name);
    }
    if let Ok(host) = std::fs::read_to_string("/etc/hostname")
        && let Some(host) = non_empty(host)
    {
        return Some(host);
    }
    jcode_env::var("HOSTNAME").map_or(None, non_empty)
}

pub async fn run_worker_stdio() -> Result<()> {
    run_worker(tokio::io::stdin(), tokio::io::stdout()).await
}

#[cfg(all(test, unix))]
#[path = "worker/terminal_tests.rs"]
mod terminal_tests;

#[cfg(test)]
#[path = "worker/transport_tests.rs"]
mod transport_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::time::{Duration, timeout};

    enum Close {
        Rotate,
        Eof,
        StalledEof,
    }

    #[tokio::test]
    async fn retiring_worker_flushes_a_backpressured_terminal_reply_before_eof() {
        check_backpressured_reply(Close::Rotate).await;
    }

    #[tokio::test]
    async fn input_eof_flushes_a_backpressured_terminal_reply() {
        check_backpressured_reply(Close::Eof).await;
    }

    #[tokio::test]
    async fn stalled_eof_flush_is_bounded_by_one_write_limit() {
        check_backpressured_reply(Close::StalledEof).await;
    }

    async fn check_backpressured_reply(close: Close) {
        let (mut input, reader) = tokio::io::duplex(1024);
        let (writer, mut output) = tokio::io::duplex(1);
        let lifecycle = WorkerLifecycle::default();
        let retire = lifecycle.retire.clone();
        let mut worker = tokio::spawn(run_worker_bound(reader, writer, false, None, lifecycle));
        // An unsupported tool gives a deterministic terminal result without
        // invoking any local tools. Only one byte can reach the peer at a time.
        let call = serde_json::json!({
            "type": "call", "id": 7, "name": "unsupported", "input": {},
            "session_id": "s", "message_id": "m", "tool_call_id": "t"
        });
        input
            .write_all(format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let mut bytes = vec![0];
        timeout(Duration::from_secs(5), output.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        if matches!(close, Close::Rotate) {
            retire.cancel();
        } else {
            input.shutdown().await.unwrap();
        }
        tokio::time::pause();
        assert!(timeout(Duration::from_secs(1), &mut worker).await.is_err());
        assert!(retire.is_cancelled(), "cannot reuse a half-closed worker");
        if matches!(close, Close::StalledEof) {
            let result = timeout(transport::WRITE_LIMIT, worker)
                .await
                .unwrap()
                .unwrap();
            assert!(result.is_err());
            return;
        }
        tokio::time::resume();
        timeout(Duration::from_secs(5), output.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert!(matches!(
            serde_json::from_slice::<Frame>(&bytes).unwrap(),
            Frame::Result {
                id: 7,
                error: Some(_),
                ..
            }
        ));
    }
}
