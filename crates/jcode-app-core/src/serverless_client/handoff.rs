//! A completed handoff, never a transport failure, authorizes continuation.
use super::*;
use jcode_serverless::gateway::{LiveTurnProgress, TurnRequest};
use reqwest::StatusCode;

pub(super) enum Progress {
    Snapshot(LiveTurnProgress),
    Handoff,
}
pub(super) type ProgressSender = tokio::sync::mpsc::UnboundedSender<Progress>;

pub(super) struct NativeTurn<'a> {
    pub execution: &'a exec_worker::ExecutionWorker,
    pub generation: u64,
    pub progress: &'a ProgressSender,
    pub interleaves: Option<&'a InterleaveForwarder>,
}

pub(super) enum TurnOutcome {
    Finished(String, Option<String>),
    Handoff(String),
}

impl TurnOutcome {
    pub(super) fn parse(status: StatusCode, body: &str) -> Result<Self> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Handoff {
            handoff: String,
        }
        #[derive(serde::Deserialize)]
        struct Finished {
            response: String,
            served_account: Option<String>,
        }
        anyhow::ensure!(
            status == StatusCode::OK,
            "hosted turn outcome unknown: unexpected turn response status"
        );
        // Deserialize the original bytes into the chosen shape to catch
        // duplicate fields, which a Value alone would silently overwrite.
        let value: serde_json::Value = serde_json::from_str(body)
            .context("hosted turn outcome unknown: unreadable turn response")?;
        anyhow::ensure!(
            value.is_object(),
            "hosted turn outcome unknown: malformed turn response"
        );
        if value.get("handoff").is_some() {
            let Handoff { handoff } = serde_json::from_str(body)
                .context("hosted turn outcome unknown: ambiguous handoff")?;
            anyhow::ensure!(
                uuid::Uuid::parse_str(&handoff).is_ok() && handoff.len() == 36,
                "hosted turn outcome unknown: invalid handoff token"
            );
            return Ok(Self::Handoff(handoff));
        }
        let Finished {
            response,
            served_account,
        } = serde_json::from_str(body)
            .context("hosted turn outcome unknown: unreadable turn response")?;
        Ok(Self::Finished(response, served_account))
    }
}

/// Legacy gateways can report an otherwise recoverable rejection on a later
/// inference, after earlier rounds have already run tools. Do not replay the
/// original turn, but preserve more specific stop reasons from newer gateways.
fn prevent_replay(error: anyhow::Error, reason: &'static str) -> anyhow::Error {
    if crate::network_retry::hosted_turn_stop(&error.to_string()).is_some() {
        error
    } else {
        error.context(format!("hosted turn outcome unknown: {reason}"))
    }
}

fn finish(
    request: &TurnRequest,
    status: StatusCode,
    body: String,
    observed: bool,
) -> Result<TurnOutcome> {
    anyhow::ensure!(
        status == StatusCode::OK || status.is_client_error() || status.is_server_error(),
        "hosted turn outcome unknown: unexpected turn response status"
    );
    // Older runtimes did not label reverse-channel failures. Agent-native
    // workers can also execute tools before the first progress event arrives.
    let worker_uncertain =
        request.provider == "worker"
            && !status.is_success()
            && body
                .trim()
                .strip_prefix("turn execution or persistence failed: ")
                .is_some_and(|reason| {
                    request.context.as_ref().is_some_and(|context| {
                        context.worker_owns_loop || context.worker_handles_tools
                    }) || reason.contains("inference worker disconnected")
                        || reason.contains("inference writer disconnected")
                        || reason.contains("no attached inference worker for session")
                });
    let result = turn_outcome(status, body);
    if worker_uncertain {
        result.map_err(|err| prevent_replay(err, "worker failed during turn execution"))
    } else if observed {
        result.map_err(|err| prevent_replay(err, "gateway failed after turn progress"))
    } else {
        result
    }
}

pub(super) async fn submit(
    gateway_url: &str,
    session_id: &str,
    grant: &str,
    request: TurnRequest,
    native: Option<&NativeTurn<'_>>,
) -> Result<(String, Option<String>)> {
    if let Some(context) = &request.context {
        conversation::require_context_support(
            gateway_url,
            context.route.is_some(),
            context.allow_account_failover || context.reasoning_effort.is_some(),
            request.provider == "worker",
            context.worker_handles_tools && !context.worker_owns_loop,
        )
        .await?;
    }
    let turn_id = uuid::Uuid::new_v4().to_string();
    // Stop always targets the same turn, even while the worker is reattaching.
    // Keep its connection pool separate from the retiring gateway's sockets.
    let cancel = cancellation::register(
        &build_client(gateway_url, None)?,
        gateway_url,
        session_id,
        grant,
        &turn_id,
    );
    let (_in_flight, supersede_stale) = in_flight::enter(session_id);
    let turn = Submission {
        gateway_url,
        session_id,
        grant,
        turn_id: &turn_id,
        request,
        native,
        cancel,
        supersede_stale,
    };
    let mut resume: Option<String> = None;
    let mut tokens = std::collections::HashSet::new();
    loop {
        let result = turn.attempt(resume.as_deref()).await;
        // In particular, a failed resume must not trigger the fresh-turn
        // missing-vault-account retry in ServerlessGatewayProvider::complete.
        let outcome = if resume.is_some() {
            result.map_err(|err| prevent_replay(err, "continuation failed"))?
        } else {
            result?
        };
        match outcome {
            TurnOutcome::Finished(reply, account) => return Ok((reply, account)),
            TurnOutcome::Handoff(token) => {
                let native = native.context("hosted turn outcome unknown: unsolicited handoff")?;
                turn.check_cancelled()?;
                anyhow::ensure!(
                    tokens.insert(token.clone()),
                    "hosted turn outcome unknown: repeated handoff"
                );
                if native.progress.send(Progress::Handoff).is_err() {
                    crate::logging::debug("Handoff progress receiver closed");
                }
                let worker = native.execution;
                anyhow::ensure!(
                    worker.generation() == native.generation,
                    "hosted turn outcome unknown: execution workspace changed"
                );
                let sid = worker
                    .ensure_ready_for_turn(gateway_url, grant)
                    .await
                    .context("hosted turn outcome unknown: handoff worker attachment failed")?;
                anyhow::ensure!(
                    sid == session_id && worker.generation() == native.generation,
                    "hosted turn outcome unknown: execution workspace changed"
                );
                resume = Some(token);
            }
        }
    }
}

struct Submission<'a> {
    gateway_url: &'a str,
    session_id: &'a str,
    grant: &'a str,
    turn_id: &'a str,
    request: TurnRequest,
    native: Option<&'a NativeTurn<'a>>,
    cancel: cancellation::Registration,
    supersede_stale: bool,
}

impl Submission<'_> {
    fn check_cancelled(&self) -> Result<()> {
        anyhow::ensure!(
            !self.cancel.cancelled()
                && !crate::turn_cancel_registry::active_turn_signals(self.session_id)
                    .iter()
                    .any(|signal| signal.is_set()),
            "turn cancelled before remote submission"
        );
        Ok(())
    }

    async fn attempt(&self, resume: Option<&str>) -> Result<TurnOutcome> {
        // Never reuse a connection to a draining gateway. A dedicated path
        // prevents older servers ignoring the token and replaying /turn.
        let client = build_client(self.gateway_url, None)?;
        let path = if resume.is_some() { "resume" } else { "turn" };
        let url = format!(
            "{}/v1/sessions/{}/{path}",
            self.gateway_url.trim_end_matches('/'),
            self.session_id
        );
        let mut post = client
            .post(&url)
            .header(jcode_serverless::gateway::TURN_ID_HEADER, self.turn_id)
            .header("x-jcode-client-os", std::env::consts::OS)
            .header("x-jcode-client-version", client_version_header())
            .header(jcode_serverless::gateway::STREAM_TURN_HEADER, "1")
            .header(
                jcode_serverless::gateway::CAPABILITIES_HEADER,
                "turns.v1,turns.recovery.v1",
            )
            .header(GRANT_HEADER, self.grant);
        if self.native.is_some() {
            post = post.header("x-jcode-handoff", "v1");
        }
        if let Some(token) = resume {
            post = post.header("x-jcode-resume", token);
        } else {
            // Only the first submission can supersede an orphaned turn.
            post = post.header(
                jcode_serverless::gateway::SUPERSEDE_STALE_TURN_HEADER,
                if self.supersede_stale { "1" } else { "0" },
            );
        }
        self.check_cancelled()?;
        if resume.is_none()
            && let Some(native) = self.native
        {
            // Health checks and vault repair can outlive the worker attached
            // by complete(). Only reconnect before delivery, to the same workspace.
            let worker = native.execution;
            anyhow::ensure!(
                worker.generation() == native.generation,
                "execution workspace changed before turn submission"
            );
            let sid = worker.ensure_ready(self.gateway_url, self.grant).await?;
            anyhow::ensure!(
                sid == self.session_id && worker.generation() == native.generation,
                "execution workspace changed before turn submission"
            );
            self.check_cancelled()?;
        }
        // Interleaves must outlive the POST headers, including the SSE body.
        let response = self.receive(&client, post, &url);
        tokio::pin!(response);
        if let Some(fwd) = self.native.and_then(|turn| turn.interleaves) {
            tokio::select! {
                result = &mut response => result,
                _ = fwd.run(&client, self.gateway_url, self.session_id, self.grant, self.turn_id) => response.await,
            }
        } else {
            response.await
        }
    }

    // A broken SSE connection says nothing about execution. Only GET the
    // original turn. In particular, never accept a handoff from this path.
    async fn lookup_result(
        &self,
        client: &reqwest::Client,
        progress: Option<&ProgressSender>,
    ) -> Option<TurnOutcome> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Receipt {
            session_id: String,
            turn_id: String,
            response: String,
            served_account: Option<String>,
        }
        let url = format!(
            "{}/v1/sessions/{}/turns/{}/result",
            self.gateway_url.trim_end_matches('/'),
            self.session_id,
            self.turn_id
        );
        crate::logging::info("Hosted stream lost, checking original turn without resubmitting");
        let mut last_seq = None;
        let mut misses = 0;
        loop {
            self.check_cancelled().ok()?;
            let response = client
                .get(&url)
                .header(GRANT_HEADER, self.grant)
                .timeout(Duration::from_secs(5))
                .send()
                .await;
            self.check_cancelled().ok()?;
            match response {
                Ok(r) if r.status() == StatusCode::OK => {
                    let receipt = r.json::<Receipt>().await.ok()?;
                    if receipt.session_id != self.session_id || receipt.turn_id != self.turn_id {
                        return None;
                    }
                    self.check_cancelled().ok()?;
                    return Some(TurnOutcome::Finished(
                        receipt.response,
                        receipt.served_account,
                    ));
                }
                Ok(r) if r.status() == StatusCode::ACCEPTED => {
                    let snapshot = r.json::<LiveTurnProgress>().await.ok()?;
                    if let Some(tx) = progress
                        && last_seq != Some(snapshot.seq)
                    {
                        last_seq = Some(snapshot.seq);
                        tx.send(Progress::Snapshot(snapshot)).ok()?;
                    }
                    misses = 0;
                }
                Ok(r) if !r.status().is_server_error() => return None,
                _ => {
                    misses += 1;
                    if misses >= 10 {
                        return None;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn receive(
        &self,
        client: &reqwest::Client,
        post: reqwest::RequestBuilder,
        url: &str,
    ) -> Result<TurnOutcome> {
        let progress = self.native.map(|turn| turn.progress);
        let mut observed = false;
        let send = post.json(&self.request).send();
        tokio::pin!(send);
        let resp = if let Some(progress) = progress {
            let poll = poll_turn_progress(
                client,
                self.gateway_url,
                self.session_id,
                self.grant,
                self.turn_id,
                progress,
                &mut observed,
            );
            tokio::select! {
                resp = &mut send => resp,
                _ = poll => send.await,
            }
        } else {
            send.await
        }
        .map_err(|error| {
            if error.is_connect() && !observed {
                anyhow::Error::new(error).context(format!("failed to connect to {url}"))
            } else {
                anyhow::Error::new(error)
                    .context("hosted turn outcome unknown: lost submission response")
            }
        })?;
        let status = resp.status();
        let (status, body) = if status == StatusCode::OK
            && resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        {
            let can_lookup = resp
                .headers()
                .get("x-jcode-turn-result")
                .is_some_and(|v| v == "v1");
            match read_turn_events(resp, progress, &mut observed).await {
                Ok(end) => end,
                Err(error) if can_lookup && error.is::<std::io::Error>() => {
                    return self.lookup_result(client, progress).await.ok_or(error);
                }
                Err(error) => return Err(error),
            }
        } else {
            // An incomplete error body is no more conclusive than an incomplete
            // success. reqwest's text() also silently replaces invalid UTF-8.
            let bytes = resp
                .bytes()
                .await
                .context("hosted turn outcome unknown: unreadable turn response")?;
            let body = std::str::from_utf8(&bytes)
                .context("hosted turn outcome unknown: invalid turn response encoding")?;
            (status, body.to_owned())
        };
        finish(&self.request, status, body, observed)
    }
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
