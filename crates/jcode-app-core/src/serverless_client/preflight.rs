//! Reconnect only while the native turn is still local. No turn ID, submission,
//! handoff, or provider retry belongs in this loop.
use super::{
    NativeTurn, Progress, conversation, credential_lifecycle::sandbox::Enrollment,
    prewarm::TurnClient,
};
use crate::message::ConnectionPhase;
use crate::network_retry::{NetworkChanges, SERVERLESS_RECONNECT_EXHAUSTED};
use crate::turn_cancel_registry;
use anyhow::{Result, ensure};
use jcode_serverless::gateway::TurnRequest;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_WAIT: Duration = Duration::from_secs(5 * 60);
const INITIAL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(20);
// The worker writes from a spawned task and has more to initialize than
// /health. Starting both in the same poll often costs a second full RTT.
// Limit the head start to a fraction of a typical RTT, never a fixed sleep.
const WORKER_LEAD: Duration = Duration::from_millis(8);

pub(super) fn transient_http(error: &reqwest::Error) -> bool {
    if let Some(status) = error.status() {
        return crate::network_retry::transient_gateway_status(status.as_u16());
    }
    error.is_connect() || error.is_timeout() || error.is_request() || error.is_body()
}

// Use transport types, never text from an HTTP rejection, account or workspace.
fn transient(error: &anyhow::Error) -> bool {
    if let Some(http) = error.downcast_ref::<reqwest::Error>() {
        return transient_http(http);
    }
    error.is::<tokio::time::error::Elapsed>()
        || error.downcast_ref::<std::io::Error>().is_some_and(|io| {
            // getaddrinfo failures have no portable ErrorKind. Classify
            // only the underlying I/O error, never a server response body.
            matches!(
                io.kind(),
                ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::NotConnected
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkDown
                    | ErrorKind::TimedOut
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            ) || crate::network_retry::classify_network_interruption(io).is_some()
        })
}

pub(super) struct Prepared {
    pub client: TurnClient,
    pub grant: String,
    pub progress: conversation::ProgressMode,
    pub continuity: bool,
    pub sandbox: Option<Enrollment>,
    pub device_offline: bool,
}

/// An unavailable reverse transport is not a failure of the serverless
/// agent. Only defer a transport error while confirming a native, managed
/// turn. Reject changed bindings, worker inference and device callbacks.
pub(super) fn device_error(
    ready: Result<String>,
    session: &str,
    request: &TurnRequest,
    candidate: bool,
) -> Result<Option<anyhow::Error>> {
    match ready {
        Ok(id) => {
            ensure!(
                id == session,
                "execution workspace changed before turn submission"
            );
            Ok(None)
        }
        Err(error)
            if candidate
                && transient(&error)
                && matches!(request.provider.as_str(), "openai" | "anthropic")
                && request.context.as_ref().is_some_and(|c| {
                    c.inference_binding.is_none()
                        && !c.worker_owns_loop
                        && !c.worker_handles_tools
                        && c.jarvis.is_none()
                        && !conversation::has_video(c)
                }) =>
        {
            Ok(Some(error))
        }
        Err(error) => Err(error),
    }
}

impl NativeTurn<'_> {
    pub(super) async fn prepare(
        &self,
        gateway: &str,
        session: &str,
        fallback_grant: &str,
        request: &TurnRequest,
    ) -> Result<Prepared> {
        // Stop must interrupt even a stalled upgrade. There is nothing to
        // cancel on the gateway until handoff::submit creates a turn ID.
        let stop = CancellationToken::new();
        let signal = stop.clone();
        let _guard =
            turn_cancel_registry::remote::register(session, Arc::new(move || signal.cancel()));
        let check_binding = || -> Result<()> {
            ensure!(
                self.execution.generation() == self.generation,
                "execution workspace changed before turn submission"
            );
            ensure!(
                !turn_cancel_registry::active_turn_signals(session)
                    .iter()
                    .any(|s| s.is_set()),
                "turn cancelled before remote submission"
            );
            Ok(())
        };
        let connect = async |retry: bool| -> Result<Prepared> {
            check_binding()?;
            let start = std::time::Instant::now();
            let candidate =
                gateway == super::DEFAULT_SERVERLESS_URL && self.grant_lifecycle.is_some();
            let health = async |transport: Option<TurnClient>| -> Result<_> {
                let probe = std::time::Instant::now();
                let client = match transport {
                    Some(client) => client,
                    None => TurnClient::new(gateway)?,
                };
                let support = conversation::check_gateway(
                    &client.http,
                    gateway,
                    request.context.as_ref(),
                    request.provider == "worker",
                )
                .await?;
                check_binding()?;
                Ok((client, support, probe.elapsed(), start.elapsed()))
            };
            // A route-change hint isn't proof of recovery. As before, gate
            // both renewal and replacement on a successful probe on retries.
            let recovered = if retry {
                Some(health(None).await?)
            } else {
                None
            };
            let renewal = std::time::Instant::now();
            let grant = match self.grant_lifecycle {
                Some(lifecycle) => lifecycle.grant(&request.provider).await?,
                None => fallback_grant.to_owned(),
            };
            let grant_time = renewal.elapsed();
            check_binding()?;
            // Allow dials to finish during renewal. A retry always goes to a
            // fresh endpoint, not a socket from the network we just lost.
            let warm = if retry {
                Default::default()
            } else {
                self.execution.warmup.take(gateway)
            };
            let warm_worker = warm.worker.is_some();
            let warm_http = warm.http_ready;
            let priming_http = warm.priming.is_some();
            let routed = gateway == super::DEFAULT_SERVERLESS_URL || warm.request_routed;
            let worker = async {
                let dial = std::time::Instant::now();
                let mut ready = self
                    .execution
                    .attach_for_turn(gateway, &grant, warm.worker)
                    .await;
                check_binding()?;
                // A stale idle socket is not evidence that this device is
                // offline. Try the ordinary fresh upgrade before allowing
                // device-less chat. Never redial an explicit refusal.
                if warm_worker && ready.as_ref().is_err_and(transient) {
                    ready = self.execution.ensure_ready_for_turn(gateway, &grant).await;
                    check_binding()?;
                }
                Ok::<_, anyhow::Error>((
                    device_error(ready, session, request, candidate)?,
                    dial.elapsed(),
                    start.elapsed(),
                ))
            };
            let (
                (mut offline, worker_time, attached),
                (mut client, mut support, mut health_time, checked),
            ) = if let Some(recovered) = recovered {
                (worker.await?, recovered)
            } else if routed {
                // Poll the same upgrade throughout. A quick success or refusal
                // ends the lead immediately. Never delay a cold HTTP dial for
                // an already warm worker, or relax the recheck below.
                tokio::pin!(worker);
                if warm_worker == warm_http
                    && let Ok(ready) = tokio::time::timeout(WORKER_LEAD, &mut worker).await
                {
                    (ready?, health(warm.turn).await?)
                } else {
                    tokio::try_join!(biased; worker, health(warm.turn))?
                }
            } else {
                // A custom origin may pin the upstream at TCP accept.
                (worker.await?, health(None).await?)
            };
            // The live GET has its own result. Cancel any slower idle probe.
            drop(warm.priming);
            // A quick health reply must not authorize a turn after a slower
            // upgrade to a different generation. The edge chooses the active
            // upstream for each request, even on this same TLS connection.
            let recheck = !retry && checked < attached;
            if recheck {
                let (next, current, elapsed, _) = health(Some(client)).await?;
                client = next;
                support = current;
                health_time += elapsed;
            }
            check_binding()?;
            let enrollment = std::time::Instant::now();
            let sandbox = if support.sandbox
                && candidate
                && let Some(lifecycle) = self.grant_lifecycle
            {
                let value = lifecycle
                    .sandbox_enrollment(gateway, session, &grant, request)
                    .await;
                check_binding()?;
                value
            } else {
                None
            };
            let enrollment_time = enrollment.elapsed();
            // A slow capability or enrollment probe may have outlived the
            // first worker. Recheck even when we won the speculative dial.
            if offline.is_none() {
                offline = device_error(
                    self.execution.ensure_ready(gateway, &grant).await,
                    session,
                    request,
                    candidate && support.sandbox,
                )?;
                check_binding()?;
            }
            // If the gateway or account did not opt in, retain the original
            // reconnect behavior. Never turn an upgrade error into a launch.
            let device_offline = offline.is_some();
            if sandbox.is_none()
                && let Some(error) = offline
            {
                return Err(error);
            }
            crate::logging::event_info(
                "HOSTED_PREFLIGHT",
                [
                    ("session", session.to_owned()),
                    ("warm_worker", warm_worker.to_string()),
                    ("warm_http", warm_http.to_string()),
                    ("priming_http", priming_http.to_string()),
                    ("retry", retry.to_string()),
                    ("grant_ms", grant_time.as_millis().to_string()),
                    ("worker_ms", worker_time.as_millis().to_string()),
                    ("recheck", recheck.to_string()),
                    ("health_ms", health_time.as_millis().to_string()),
                    ("enrollment_ms", enrollment_time.as_millis().to_string()),
                    ("elapsed_ms", start.elapsed().as_millis().to_string()),
                ],
            );
            Ok(Prepared {
                client,
                grant,
                progress: support.progress,
                continuity: support.continuity,
                sandbox,
                device_offline,
            })
        };
        let reconnect = async {
            let mut changes = NetworkChanges::new();
            let mut delay = INITIAL_BACKOFF;
            let mut retry = false;
            loop {
                match connect(retry).await {
                    Err(error) if transient(&error) => {
                        let reason = if error.is::<tokio::time::error::Elapsed>() {
                            "worker attachment timed out"
                        } else if error.is::<reqwest::Error>() {
                            "gateway health check failed"
                        } else {
                            "worker connection or grant renewal failed"
                        };
                        crate::logging::warn(&format!(
                            "Serverless {reason} before submission for {session}. Checking gateway on network change or in {}s",
                            delay.as_secs()
                        ));
                        self.progress
                            .send(Progress::Connection(
                                ConnectionPhase::Connecting,
                                "Serverless unavailable. Reconnecting automatically…",
                            ))
                            .await?;
                        // A link can come up before DHCP or DNS. Check /health
                        // immediately, then allow a short settling retry.
                        delay = if changes.wait(delay).await {
                            INITIAL_BACKOFF
                        } else {
                            (delay * 2).min(MAX_BACKOFF)
                        };
                        retry = true;
                    }
                    Ok(ready) if retry => {
                        self.progress
                            .send(Progress::Connection(
                                ConnectionPhase::SendingRequest,
                                "Reconnected. Sending your message…",
                            ))
                            .await?;
                        return Ok(ready);
                    }
                    result => return result,
                }
            }
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => anyhow::bail!("turn cancelled before remote submission"),
            _ = tokio::time::sleep(MAX_WAIT) => anyhow::bail!(SERVERLESS_RECONNECT_EXHAUSTED),
            result = reconnect => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network_retry::{HostedTurnStop, classify_network_interruption, hosted_turn_stop};
    use crate::serverless_client::{exec_worker::ExecutionWorker, live_relay::progress_channel};
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::time::{advance, timeout};

    #[test]
    fn only_plain_hosted_chat_can_defer_a_missing_device() {
        let mut request: TurnRequest = serde_json::from_value(serde_json::json!({
            "provider":"openai", "prompt":"hello", "context":{}
        }))
        .unwrap();
        let missing = || Err(std::io::Error::from(ErrorKind::NotConnected).into());
        assert!(
            device_error(missing(), "s", &request, true)
                .unwrap()
                .is_some()
        );
        assert!(
            device_error(Ok("s".into()), "s", &request, true)
                .unwrap()
                .is_none()
        );
        assert!(device_error(Ok("different".into()), "s", &request, true).is_err());
        assert!(device_error(missing(), "s", &request, false).is_err());
        assert!(device_error(Err(anyhow::anyhow!("rejected")), "s", &request, true).is_err());
        request.provider = "worker".into();
        assert!(device_error(missing(), "s", &request, true).is_err());
        request.provider = "anthropic".into();
        request.context.as_mut().unwrap().jarvis =
            Some(jcode_serverless::gateway::JarvisMode::AlwaysOn);
        assert!(device_error(missing(), "s", &request, true).is_err());
        request.context.as_mut().unwrap().jarvis = None;
        request
            .context
            .as_mut()
            .unwrap()
            .history
            .push(serde_json::json!({"content":[{"type":"video"}]}));
        assert!(device_error(missing(), "s", &request, true).is_err());
    }

    #[tokio::test]
    async fn stalled_worker_wait_is_bounded_and_cannot_follow_a_session_change() {
        let _runtime = crate::serverless_client::test_runtime();
        for rebind in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let gateway = format!("http://{}", listener.local_addr().unwrap());
            let worker = ExecutionWorker::new(std::env::current_dir().unwrap());
            let execution = worker.clone();
            let (progress, mut events) = progress_channel();
            let attempt = tokio::spawn(async move {
                let (session, generation) = execution.session_binding();
                let native = NativeTurn {
                    local_input: None,
                    execution: &execution,
                    generation,
                    progress: &progress,
                    interleaves: None,
                    grant_lifecycle: None,
                };
                let request = TurnRequest {
                    prompt: "stay local".into(),
                    plan_title: None,
                    provider: "anthropic".into(),
                    context: None,
                };
                native.prepare(&gateway, &session, "grant", &request).await
            });
            let mut peer = BufReader::new(listener.accept().await.unwrap().0);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(peer.read_line(&mut headers).await.unwrap(), 0);
            }
            assert!(headers.contains("/worker HTTP"));
            tokio::time::pause();
            advance(Duration::from_secs(16)).await;
            assert!(matches!(
                events.recv().await,
                Some(Progress::Connection(ConnectionPhase::Connecting, _))
            ));
            if rebind {
                worker.set_session_id("another-session");
                advance(Duration::from_secs(3)).await;
            } else {
                advance(MAX_WAIT).await;
            }
            let err = attempt.await.unwrap().err().unwrap();
            tokio::time::resume();
            if rebind {
                assert!(err.to_string().contains("workspace changed"));
            } else {
                assert_eq!(err.to_string(), SERVERLESS_RECONNECT_EXHAUSTED);
                assert_eq!(
                    hosted_turn_stop(&err.to_string()),
                    Some(HostedTurnStop::RetryBudget)
                );
                assert!(classify_network_interruption(err.as_ref()).is_none());
            }
            assert_eq!(peer.read_line(&mut String::new()).await.unwrap(), 0);
            assert!(
                timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err()
            );
        }
    }
}
