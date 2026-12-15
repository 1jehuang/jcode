//! A lost event stream is not a failed turn. Read the original result only.
use super::{GRANT_HEADER, LiveTurnProgress, Progress, ProgressSender, Submission, TurnOutcome};
use anyhow::{Context, Result, ensure};
use jcode_provider_core::recovery::{CANCELLED, HOSTED_UNKNOWN};
use reqwest::StatusCode;
use std::time::Duration;

const MAX_MISSES: u8 = 10;
const POLL_DELAY: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

// This endpoint has no continuation variant. In particular a handoff field
// must not be accepted, even alongside an otherwise valid final response.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    session_id: String,
    turn_id: String,
    response: String,
    served_account: Option<String>,
}

enum Lookup {
    Pending(LiveTurnProgress),
    Finished(Receipt),
}

async fn read_result(request: reqwest::RequestBuilder) -> Result<Lookup> {
    let response = request
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    let status = response.status();
    ensure!(
        matches!(status, StatusCode::OK | StatusCode::ACCEPTED),
        "unexpected lookup status {status}"
    );
    let bytes = response.bytes().await?;
    // Struct deserialization also accepts positional arrays. Require an object
    // and decode the original bytes so duplicate fields cannot be hidden.
    ensure!(
        bytes.trim_ascii_start().starts_with(b"{"),
        "expected a result object"
    );
    if status == StatusCode::OK {
        Ok(Lookup::Finished(serde_json::from_slice(&bytes)?))
    } else {
        Ok(Lookup::Pending(serde_json::from_slice(&bytes)?))
    }
}

fn retryable_get(error: &anyhow::Error) -> bool {
    // Only failures of this read are safe to retry, including a severed body.
    // A protocol or identity mismatch is not a transient delivery failure.
    error.downcast_ref::<reqwest::Error>().is_some_and(|e| {
        !e.is_builder() && e.status().is_none_or(|status| status.is_server_error())
    })
}

impl Submission<'_> {
    pub(super) async fn lookup_result(
        &self,
        client: &reqwest::Client,
        progress: Option<&ProgressSender>,
    ) -> Result<TurnOutcome> {
        crate::logging::info("Hosted stream lost, checking original turn without resubmitting");
        // Stop must win even while reading headers, a stalled body, or sleeping
        // between polls. It is not another instance of the original SSE error.
        let result = tokio::select! {
            biased;
            _ = self.cancel.stopped() => anyhow::bail!(CANCELLED),
            result = self.poll_result(client, progress) => result,
        };
        self.check_cancelled().context(CANCELLED)?;
        let receipt = result.context(format!(
            "{HOSTED_UNKNOWN} could not verify original turn result"
        ))?;
        Ok(TurnOutcome::Finished(
            receipt.response,
            receipt.served_account,
        ))
    }

    async fn poll_result(
        &self,
        client: &reqwest::Client,
        progress: Option<&ProgressSender>,
    ) -> Result<Receipt> {
        let url = format!(
            "{}/v1/sessions/{}/turns/{}/result",
            self.gateway_url.trim_end_matches('/'),
            self.session_id,
            self.turn_id
        );
        let mut last_seq = None;
        let mut misses = 0;
        loop {
            self.check_cancelled()?;
            let result = read_result(client.get(&url).header(GRANT_HEADER, self.grant)).await;
            self.check_cancelled()?;
            match result {
                Ok(Lookup::Finished(receipt)) => {
                    ensure!(
                        receipt.session_id == self.session_id && receipt.turn_id == self.turn_id,
                        "receipt does not match the original turn"
                    );
                    return Ok(receipt);
                }
                Ok(Lookup::Pending(snapshot)) => {
                    if let Some(tx) = progress
                        && last_seq.is_none_or(|seq| snapshot.seq > seq)
                    {
                        last_seq = Some(snapshot.seq);
                        tx.send(Progress::Snapshot(snapshot))
                            .map_err(|_| anyhow::anyhow!("progress receiver closed"))?;
                    }
                    misses = 0;
                }
                Err(error) if retryable_get(&error) && misses + 1 < MAX_MISSES => misses += 1,
                Err(error) => return Err(error),
            }
            tokio::time::sleep(POLL_DELAY).await;
        }
    }
}
