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
        let value: serde_json::Value = serde_json::from_str(body)
            .context("hosted turn outcome unknown: unreadable turn response")?;
        if status == StatusCode::OK
            && value.get("handoff").is_some()
            && let Ok(Handoff { handoff }) = serde_json::from_str(body)
        {
            anyhow::ensure!(
                uuid::Uuid::parse_str(&handoff).is_ok() && handoff.len() == 36,
                "hosted turn outcome unknown: invalid handoff token"
            );
            return Ok(Self::Handoff(handoff));
        }
        anyhow::ensure!(
            value.get("handoff").is_none(),
            "hosted turn outcome unknown: ambiguous handoff"
        );
        let response = value["response"]
            .as_str()
            .context("hosted turn outcome unknown: missing turn response")?;
        Ok(Self::Finished(
            response.to_owned(),
            value["served_account"].as_str().map(str::to_owned),
        ))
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
            result.context("hosted turn outcome unknown: continuation failed")?
        } else {
            result?
        };
        match outcome {
            TurnOutcome::Finished(reply, account) => return Ok((reply, account)),
            TurnOutcome::Handoff(token) => {
                let native = native.context("hosted turn outcome unknown: unsolicited handoff")?;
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
        anyhow::ensure!(
            !self.cancel.cancelled()
                && !crate::turn_cancel_registry::active_turn_signals(self.session_id)
                    .iter()
                    .any(|signal| signal.is_set()),
            "turn cancelled before remote submission"
        );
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

    async fn receive(
        &self,
        client: &reqwest::Client,
        post: reqwest::RequestBuilder,
        url: &str,
    ) -> Result<TurnOutcome> {
        let progress = self.native.map(|turn| turn.progress);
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
            );
            tokio::select! {
                resp = &mut send => resp,
                _ = poll => send.await,
            }
        } else {
            send.await
        }
        .map_err(|error| {
            if error.is_connect() {
                anyhow::Error::new(error).context(format!("failed to connect to {url}"))
            } else {
                anyhow::Error::new(error)
                    .context("hosted turn outcome unknown: lost submission response")
            }
        })?;
        let status = resp.status();
        if status == StatusCode::OK
            && resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"))
        {
            let (status, body) = read_turn_events(resp, progress).await?;
            return turn_outcome(status, body);
        }
        let body = if status.is_success() {
            resp.text()
                .await
                .context("hosted turn outcome unknown: unreadable turn response")?
        } else {
            resp.text()
                .await
                .unwrap_or_else(|error| format!("<could not read error response: {error}>"))
        };
        turn_outcome(status, body)
    }
}

#[cfg(test)]
#[path = "handoff_tests.rs"]
mod tests;
