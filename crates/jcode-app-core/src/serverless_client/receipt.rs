//! Repair only the lost channel. Neither a dead worker nor a lost event stream
//! authorizes another turn, a continuation or a tool receipt replay.
use super::{
    FinishedTurn, GRANT_HEADER, LiveTurnProgress, Progress, ProgressOffset, ProgressSender,
    RESPONSE_USAGE_HEADER, ResponseUsage, SERVING_MODEL_HEADER, SESSION_API_COST_HEADER,
    SessionApiCost, Submission, TurnOutcome, exec_worker::PendingWorker,
};
use crate::message::ConnectionPhase;
use crate::network_retry::{NetworkRecoveryOutcome, NetworkRecoveryTracker};
use crate::serverless_client::continuity::{RECEIPT_BUDGET, Recovery};
use anyhow::{Context, Result, ensure};
use jcode_provider_core::recovery::{CANCELLED, HOSTED_UNKNOWN};
use jcode_serverless::gateway::PROGRESS_FROM_HEADER;
use jcode_tool_types::UnknownToolOutcome;
use reqwest::StatusCode;
use std::time::Duration;

const MAX_MISSES: u8 = 10;
/// Bound unattended lookups. A native desktop still supervising its original
/// worker must not strand a live turn just because other sites are reachable.
const MAX_TRANSPORT_MISSES: u32 = 60;
const MAX_TRANSPORT_DELAY: Duration = Duration::from_secs(15);
const POLL_DELAY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const RESULT_TRANSFER_LIMIT: Duration = Duration::from_secs(120);
const OFFLINE_RECHECK: Duration = Duration::from_secs(20);
// Both schedules end after 31.75s of sleeps. Worker inference cannot
// afford the native schedule's gap from 15.75s to 31.75s: its job expires
// after 30s. Keep a finite turn-wide budget even on a flapping connection.
const MAX_NATIVE_ATTEMPTS: u32 = 7;
const MAX_WORKER_ATTEMPTS: u32 = 18;

// This endpoint has no continuation variant. In particular a handoff field
// must not be accepted, even alongside an otherwise valid final response.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    session_id: String,
    turn_id: String,
    response: String,
    served_account: Option<String>,
    served_model: Option<String>,
    response_usage: Option<ResponseUsage>,
    #[serde(
        default,
        deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
    )]
    session_api_cost: Option<SessionApiCost>,
}

enum Lookup {
    Pending {
        snapshot: LiveTurnProgress,
        grant: String,
        partial: bool,
    },
    Finished(Receipt),
}

/// Shared by the original stream and any later result lookup. Even a gateway
/// that accepts upgrades then immediately closes them cannot spin this loop.
pub(super) struct WorkerRepair<'a> {
    worker: PendingWorker<'a>,
    attempts: u32,
    retry_at: tokio::time::Instant,
    pub(super) observed_work: bool,
}

impl WorkerRepair<'_> {
    fn backoff(provider: &str, attempts: u32) -> Option<Duration> {
        let (limit, shift) = if provider == "worker" {
            (MAX_WORKER_ATTEMPTS, attempts.min(3))
        } else {
            (MAX_NATIVE_ATTEMPTS, attempts)
        };
        (attempts < limit).then(|| Duration::from_millis(250 << shift))
    }

    async fn reconnect(&mut self, grant: &str) {
        self.attempts += 1;
        if let Err(error) = self.worker.reconnect(grant).await {
            // Never echo a private upgrade response or retry a refusal.
            crate::logging::debug("Hosted turn still pending without its original worker");
            if !error.is::<std::io::Error>() && !error.is::<tokio::time::error::Elapsed>() {
                self.attempts = MAX_WORKER_ATTEMPTS;
            }
        }
    }

    async fn during_lookup(
        &mut self,
        turn: &Submission<'_>,
        client: &reqwest::Client,
        live_grant: Option<String>,
    ) {
        let Some(delay) = Self::backoff(&turn.request.provider, self.attempts) else {
            return;
        };
        if tokio::time::Instant::now() < self.retry_at || !self.worker.disconnected() {
            return;
        }
        // A failed result GET isn't evidence of life. The original device can
        // still be needed while a large snapshot is repeatedly cut short. Only
        // a verified 202 or an independent, exact live probe permits repair.
        let grant = match live_grant {
            Some(grant) => grant,
            None => match turn.active_worker_grant(client).await {
                Ok((grant, _)) => grant,
                Err(_) => return,
            },
        };
        if turn.check_cancelled().is_ok() {
            self.reconnect(&grant).await;
            self.retry_at = tokio::time::Instant::now() + delay;
        }
    }

    pub(super) async fn watch(&mut self, turn: &Submission<'_>, client: &reqwest::Client) {
        // Bound every /progress probe, but only actual upgrades spend the
        // shared budget. A later /result 202 may be the first sign of recovery.
        let mut probes = 0;
        while let Some(delay) = Self::backoff(&turn.request.provider, self.attempts.max(probes)) {
            if !self.worker.wait_for_exit().await {
                return;
            }
            // A normal end frame can race worker EOF. Keep consuming the SSE
            // while it settles and while probing or waiting for the upgrade.
            tokio::time::sleep(delay).await;
            if !self.worker.disconnected() || turn.check_cancelled().is_err() {
                return;
            }
            probes += 1;
            match turn.active_worker_grant(client).await {
                Ok((grant, observed)) => {
                    self.observed_work |= observed;
                    self.reconnect(&grant).await;
                }
                Err(error) if retryable_get(&error) => continue,
                Err(_) => return,
            }
        }
    }
}

pub(in crate::serverless_client) fn exact_reply(
    bytes: &[u8],
    session: &str,
    turn: &str,
) -> Result<String> {
    ensure!(
        bytes.trim_ascii_start().starts_with(b"{"),
        "expected a result object"
    );
    let receipt: Receipt = serde_json::from_slice(bytes)?;
    ensure!(
        receipt.session_id == session && receipt.turn_id == turn,
        "receipt does not match the original turn"
    );
    Ok(receipt.response)
}

// A live snapshot is not an alternate encoding of a terminal reply. Inspect
// top-level keys without building a second copy of a large legacy event log.
fn decode_progress(bytes: &[u8], require_seq: bool) -> Result<LiveTurnProgress> {
    let fields: std::collections::HashMap<String, &serde_json::value::RawValue> =
        serde_json::from_slice(bytes)?;
    ensure!(
        (!require_seq || fields.contains_key("seq"))
            && ["session_id", "turn_id", "response", "handoff", "error"]
                .iter()
                .all(|key| !fields.contains_key(*key)),
        "expected active turn progress"
    );
    // Deserialize the original bytes so duplicate fields and invalid sequence
    // values fail instead of being silently normalized by a JSON map.
    Ok(serde_json::from_slice(bytes)?)
}

async fn read_result(
    turn: &Submission<'_>,
    mut request: reqwest::RequestBuilder,
    offset: ProgressOffset,
) -> Result<Lookup> {
    let grant = turn.lookup_grant().await?;
    let cursor = offset.request_header();
    if let Some(from) = &cursor {
        request = request.header(PROGRESS_FROM_HEADER, from);
    }
    // A long turn's unseen suffix can be several MiB. Keep the short stall
    // deadline for headers and each read, not for the entire download. The
    // request limit also bounds a peer that trickles bytes indefinitely.
    let response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        request
            .header(GRANT_HEADER, &grant)
            .timeout(RESULT_TRANSFER_LIMIT)
            .send(),
    )
    .await??;
    // The exact result endpoint deliberately has no failure payload. Only a
    // tracked desktop on a capable gateway can verify one via continuity.
    if response.status() == StatusCode::NOT_FOUND
        && turn.revision_supported
        && let Some(input) = turn.native.and_then(|n| n.local_input)
        && input
            .confirm_tool_loss(
                turn.gateway_url,
                &grant,
                turn.turn_id,
                &turn.request.provider,
            )
            .await
            .is_ok()
    {
        return Err(UnknownToolOutcome::new("Missing hosted tool receipt").into());
    }
    let mut response = response.error_for_status()?;
    let status = response.status();
    ensure!(
        matches!(status, StatusCode::OK | StatusCode::ACCEPTED),
        "unexpected lookup status {status}"
    );
    // Only a unique echo of this exact request can describe a suffix. An
    // older gateway (or draining owner) has no echo and sends a full snapshot.
    let mut headers = response.headers().get_all(PROGRESS_FROM_HEADER).iter();
    let partial = if let Some(from) = headers.next() {
        ensure!(
            status == StatusCode::ACCEPTED
                && headers.next().is_none()
                && cursor.as_deref().is_some_and(|expected| from == expected),
            "unexpected hosted progress offset"
        );
        true
    } else {
        false
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio::time::timeout(REQUEST_TIMEOUT, response.chunk()).await?? {
        bytes.extend_from_slice(&chunk);
    }
    // Struct deserialization also accepts positional arrays. Require an object
    // and decode the original bytes so duplicate fields cannot be hidden.
    ensure!(
        bytes.trim_ascii_start().starts_with(b"{"),
        "expected a result object"
    );
    if status == StatusCode::OK {
        Ok(Lookup::Finished(serde_json::from_slice(&bytes)?))
    } else {
        Ok(Lookup::Pending {
            // Older gateways may reply with an empty, unprojected 202.
            snapshot: decode_progress(&bytes, partial)?,
            grant,
            partial,
        })
    }
}

fn lookup_transport_failure(error: &anyhow::Error) -> bool {
    if error.is::<tokio::time::error::Elapsed>() {
        return true;
    }
    if let Some(http) = error.downcast_ref::<reqwest::Error>() {
        return !http.is_builder() && http.status().is_none();
    }
    // The grant cache retains only this typed signal for offline renewal.
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotConnected)
}

fn retryable_get(error: &anyhow::Error) -> bool {
    // Only failures of this read are safe to retry, including a severed body.
    // A protocol or identity mismatch is not a transient delivery failure.
    lookup_transport_failure(error)
        || error
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|status| status.is_server_error())
}

async fn notify(progress: Option<&ProgressSender>, phase: ConnectionPhase, detail: &'static str) {
    if let Some(tx) = progress
        && tx.send(Progress::Connection(phase, detail)).await.is_err()
    {
        crate::logging::debug("Turn receipt connection progress receiver closed");
    }
}

/// A disconnected laptop can fail many requests in seconds. Don't spend the
/// online error budget on that. Also recheck the actual gateway periodically:
/// a private network can allow the gateway but block the public probes.
async fn wait_if_offline(progress: Option<&ProgressSender>) -> bool {
    let mut tracker = NetworkRecoveryTracker::new();
    let wait = tracker.wait_for_recovery(
        true,
        std::future::pending(), // lookup_result cancels this whole future on Stop
        |_| {
            // This synchronous hook can skip a transient status under pressure.
            // Events, snapshots and handoff markers always await capacity.
            if let Some(tx) = progress
                && tx
                    .try_send(Progress::Connection(
                        ConnectionPhase::Connecting,
                        "Offline. Waiting to check the original turn",
                    ))
                    .is_err()
            {
                crate::logging::debug("Offline turn status receiver busy or closed");
            }
        },
        OFFLINE_RECHECK,
        || {},
    );
    matches!(
        tokio::time::timeout(OFFLINE_RECHECK, wait).await,
        Ok(NetworkRecoveryOutcome::RestoredAfterOffline) | Err(_)
    )
}

fn lookup_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<UnknownToolOutcome>() {
        return anyhow::anyhow!(super::UNKNOWN_TOOL_OUTCOME);
    }
    // The full error chain is shown by older clients. Do not attach a reqwest
    // cause containing the private session/turn URL, or echo a malformed body.
    let reason = match error.downcast_ref::<reqwest::Error>() {
        Some(e) if e.status() == Some(StatusCode::NOT_FOUND) => "no matching result was saved",
        Some(e)
            if matches!(
                e.status(),
                Some(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
            ) =>
        {
            "access expired or was denied"
        }
        _ if lookup_transport_failure(&error) => {
            "this device could not reach the gateway. Check your network connection"
        }
        Some(_) => "the gateway could not return the result",
        None => "the reply could not be verified",
    };
    anyhow::anyhow!("{HOSTED_UNKNOWN} could not verify original turn result: {reason}")
}

impl Submission<'_> {
    /// The failure frame is a hint, never evidence. A receipt can arrive
    /// after the submission grant expired or while the gateway finishes its
    /// checkpoint. Only repeat the GET, never the turn or the tool call.
    pub(super) async fn confirm_terminal_loss(&self) -> Result<()> {
        let Some(input) = self.native.and_then(|n| n.local_input) else {
            return Ok(());
        };
        let check = async {
            let grant = self.lookup_grant().await?;
            let read = || {
                input.confirm_tool_loss(
                    self.gateway_url,
                    &grant,
                    self.turn_id,
                    &self.request.provider,
                )
            };
            match read().await {
                Err(error) if Recovery::transient(&error) => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    read().await
                }
                result => result,
            }
        };
        tokio::select! {
            biased;
            _ = self.cancel.stopped() => anyhow::bail!(CANCELLED),
            result = tokio::time::timeout(RECEIPT_BUDGET, check) => match result {
                Ok(Ok(())) => anyhow::bail!(super::UNKNOWN_TOOL_OUTCOME),
                _ => anyhow::bail!(super::UNVERIFIED),
            }
        }
    }

    pub(super) fn worker_repair(&self) -> Option<WorkerRepair<'_>> {
        let native = self.native?;
        let worker = native.execution.pending_worker(
            self.gateway_url,
            self.grant,
            self.session_id,
            native.generation,
            self.turn_id,
        )?;
        Some(WorkerRepair {
            worker,
            attempts: 0,
            retry_at: tokio::time::Instant::now(),
            observed_work: false,
        })
    }

    async fn lookup_grant(&self) -> Result<String> {
        // Long tools can outlast the submission grant. Only the original
        // tenant's read-only lifecycle can renew it for this exact provider.
        let grant = match self.native.and_then(|native| native.grant_lifecycle) {
            Some(lifecycle) => lifecycle.grant(&self.request.provider).await?,
            None => self.grant.to_owned(),
        };
        self.check_cancelled()?;
        Ok(grant)
    }

    async fn active_worker_grant(&self, client: &reqwest::Client) -> Result<(String, bool)> {
        // /result would mark the original delivery lost and invalidate a
        // one-use handoff. /progress authenticates this live turn only.
        let grant = self.lookup_grant().await?;
        let url = format!(
            "{}/v1/sessions/{}/turns/{}/progress",
            self.gateway_url.trim_end_matches('/'),
            self.session_id,
            self.turn_id,
        );
        let response = client
            .get(&url)
            .header(PROGRESS_FROM_HEADER, "probe")
            .header(GRANT_HEADER, &grant)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status() == StatusCode::OK && response.url().as_str() == url,
            "expected active turn progress"
        );
        let bytes = response.bytes().await?;
        // LiveTurnProgress defaults every field, so an empty or unrelated
        // object isn't proof of life. The gateway always serializes seq.
        let snapshot = decode_progress(&bytes, true)?;
        self.check_cancelled()?;
        Ok((grant, snapshot.observed_work()))
    }

    pub(super) async fn lookup_result(
        &self,
        client: &reqwest::Client,
        progress: Option<&ProgressSender>,
        repair: Option<WorkerRepair<'_>>,
        offset: ProgressOffset,
    ) -> Result<TurnOutcome> {
        crate::logging::info("Hosted stream lost, checking original turn without resubmitting");
        // Stop must win even while reading headers, a stalled body, or sleeping
        // between polls. It is not another instance of the original SSE error.
        let result = tokio::select! {
            biased;
            _ = self.cancel.stopped() => anyhow::bail!(CANCELLED),
            result = self.poll_result(client, progress, repair, offset) => result,
        };
        self.check_cancelled().context(CANCELLED)?;
        let receipt = result.map_err(lookup_error)?;
        Ok(TurnOutcome::Finished(FinishedTurn {
            response: receipt.response,
            served_account: receipt.served_account,
            served_model: receipt.served_model,
            response_usage: receipt.response_usage,
            session_api_cost: receipt.session_api_cost,
        }))
    }

    async fn poll_result(
        &self,
        client: &reqwest::Client,
        progress: Option<&ProgressSender>,
        mut repair: Option<WorkerRepair<'_>>,
        mut offset: ProgressOffset,
    ) -> Result<Receipt> {
        notify(
            progress,
            ConnectionPhase::Connecting,
            "Checking the original turn without resending",
        )
        .await;
        let url = format!(
            "{}/v1/sessions/{}/turns/{}/result",
            self.gateway_url.trim_end_matches('/'),
            self.session_id,
            self.turn_id
        );
        let mut last_seq = None;
        let mut misses = 0;
        let mut transport_misses: u32 = 0;
        let mut changes = crate::network_retry::NetworkChanges::new();
        let mut connected = false;
        loop {
            self.check_cancelled()?;
            let result = read_result(
                self,
                client
                    .get(&url)
                    .header(SERVING_MODEL_HEADER, "1")
                    .header(SESSION_API_COST_HEADER, "1")
                    .header(RESPONSE_USAGE_HEADER, "1"),
                offset,
            )
            .await;
            self.check_cancelled()?;
            match result {
                Ok(Lookup::Finished(receipt)) => {
                    ensure!(
                        receipt.session_id == self.session_id && receipt.turn_id == self.turn_id,
                        "receipt does not match the original turn"
                    );
                    return Ok(receipt);
                }
                Ok(Lookup::Pending {
                    snapshot,
                    grant,
                    partial,
                }) => {
                    if !connected {
                        notify(
                            progress,
                            ConnectionPhase::Streaming,
                            "Reconnected to the original turn",
                        )
                        .await;
                        connected = true;
                    }
                    if last_seq.is_none_or(|seq| snapshot.seq > seq) {
                        last_seq = Some(snapshot.seq);
                        // A projected receipt still carries the whole worker map.
                        let frame = if partial {
                            offset.delta(snapshot, true)
                        } else {
                            offset.snapshot(snapshot)
                        };
                        if let Some(tx) = progress {
                            tx.send(frame)
                                .await
                                .map_err(|_| anyhow::anyhow!("progress receiver closed"))?;
                        }
                    }
                    if let Some(repair) = &mut repair {
                        repair.during_lookup(self, client, Some(grant)).await;
                    }
                    misses = 0;
                    transport_misses = 0;
                }
                Err(error) if retryable_get(&error) => {
                    connected = false;
                    if lookup_transport_failure(&error) {
                        if wait_if_offline(progress).await {
                            misses = 0;
                            transport_misses = 0;
                            continue;
                        }
                        // Probes look online but the gateway is unreachable:
                        // a flaky or captive network. Wait for a network change
                        // or a capped backoff rather than spending the budget.
                        transport_misses = transport_misses.saturating_add(1);
                        if transport_misses >= MAX_TRANSPORT_MISSES
                            && (progress.is_none_or(ProgressSender::is_closed)
                                || repair.as_ref().is_none_or(|r| !r.worker.still_attached()))
                        {
                            return Err(error);
                        }
                        if transport_misses == MAX_TRANSPORT_MISSES {
                            crate::logging::info(
                                "Hosted result still unreachable. Keeping the original desktop turn attached without resending",
                            );
                        }
                        if let Some(repair) = &mut repair {
                            repair.during_lookup(self, client, None).await;
                        }
                        notify(
                            progress,
                            ConnectionPhase::Connecting,
                            "Network unreachable. Waiting to check the original turn",
                        )
                        .await;
                        let delay = POLL_DELAY
                            .saturating_mul(transport_misses.min(8))
                            .min(MAX_TRANSPORT_DELAY);
                        changes.wait(delay).await;
                        continue;
                    }
                    misses += 1;
                    if misses >= MAX_MISSES {
                        return Err(error);
                    }
                    notify(
                        progress,
                        ConnectionPhase::Connecting,
                        "Retrying the result check, not the prompt",
                    )
                    .await;
                }
                Err(error) => return Err(error),
            }
            tokio::time::sleep(POLL_DELAY).await;
        }
    }
}

#[cfg(test)]
#[test]
fn worker_repair_probes_cover_the_inference_grace_without_unbounded_retries() {
    let schedule = |provider: &str| {
        (0..=MAX_WORKER_ATTEMPTS)
            .map_while(|attempt| WorkerRepair::backoff(provider, attempt))
            .map(|delay| delay.as_millis())
            .collect::<Vec<_>>()
    };
    let native = schedule("anthropic");
    assert_eq!(native, [250, 500, 1000, 2000, 4000, 8000, 16000]);
    let worker = schedule("worker");
    let mut elapsed = 0;
    let mut last_live_probe = 0;
    for gap in worker {
        assert!((250..=2000).contains(&gap));
        elapsed += gap;
        if elapsed < 30_000 {
            last_live_probe = elapsed;
        }
    }
    assert!(last_live_probe >= 29_000);
    assert_eq!(elapsed, native.iter().sum::<u128>());
    // A refused upgrade exhausts the shared watch and lookup budget.
    for provider in ["worker", "openai"] {
        assert!(WorkerRepair::backoff(provider, MAX_WORKER_ATTEMPTS).is_none());
    }
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn blocked_probes_still_allow_a_periodic_gateway_check() {
    use crate::network_retry::test_hooks::{TestNetworkHooks, with_test_network_hooks};
    let mut hooks = TestNetworkHooks::from_probe_sequence(vec![false]);
    hooks.wait = std::sync::Arc::new(|_| Box::pin(std::future::pending()));
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let start = tokio::time::Instant::now();
    assert!(with_test_network_hooks(hooks, wait_if_offline(Some(&tx))).await);
    assert_eq!(start.elapsed(), OFFLINE_RECHECK);
    assert!(matches!(
        rx.try_recv(),
        Ok(Progress::Connection(ConnectionPhase::Connecting, detail)) if detail.contains("Offline")
    ));
}
