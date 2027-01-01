//! One reader for a dispatched Infer. Only that reader can move its cursor to
//! the original registration's authenticated successor. There is no path back
//! to provider submission from this module.
use super::inference_jobs::{Answer, GRACE, Part};
use super::*;
use crate::provider::NativeToolResult;
use jcode_serverless::gateway::{InferenceCursor, InferenceStep};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};
use tokio_util::task::AbortOnDropHandle;

pub(super) struct Reader {
    pub(super) request: transport::Request,
    session: String,
    device: String,
    link: Option<uuid::Uuid>,
    through: u64,
    cursor: InferenceCursor,
    // The next provider event proves it consumed the preceding callback.
    // Until then only the answer, never the call, may travel a second time.
    answer: Option<Answer>,
}

impl Reader {
    pub(super) fn new(
        request: transport::Request,
        session: &str,
        device: &str,
        cursor: InferenceCursor,
    ) -> Self {
        Self {
            link: request.client.inference_link.get().copied(),
            request,
            session: session.to_owned(),
            device: device.to_owned(),
            through: 0,
            cursor,
            answer: None,
        }
    }

    fn ack(&self) {
        if self
            .request
            .client
            .frames
            .send(Frame::InferAck {
                id: self.request.id,
                through: self.through,
                answer: self.answer.clone(),
            })
            .is_err()
        {
            crate::logging::debug("Inference ACK deferred to the next authenticated join");
        }
    }

    async fn rejoin(&mut self, limit: Instant) -> Result<()> {
        let link = self.link.context("inference job not negotiated")?;
        let until = limit.min(Instant::now() + GRACE);
        self.cursor.record(self.through, InferenceStep::Detached)?;
        loop {
            let changed = ENV_CHANGED.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            // Keep admission and the registration identity check atomic with
            // respect to an ordinary attach that races a successful repair.
            let next = {
                let envs = SESSION_ENVS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, candidate)) =
                    submitting_slot(envs.get(&self.session), &self.device)?
                {
                    anyhow::ensure!(
                        candidate.inference_link.get() == Some(&link)
                            && !Arc::ptr_eq(candidate, &self.request.client),
                        "inference owner changed"
                    );
                    anyhow::ensure!(Instant::now() < until, "inference rejoin expired");
                    Some(candidate.submit(Frame::InferResume {
                        id: self.request.id,
                        through: self.through,
                        answer: self.answer.clone(),
                    })?)
                } else {
                    None
                }
            };
            if let Some(request) = next {
                self.request = request;
                self.cursor
                    .record(self.through, InferenceStep::Reattached)?;
                return Ok(());
            }
            timeout_at(until, changed)
                .await
                .context("inference rejoin expired")?;
        }
    }

    /// Drain complete buffered events before seeking a replacement. Neither
    /// a malformed frame, a revoked client nor an elapsed deadline can join.
    async fn read(&mut self, limit: Duration) -> Result<Frame> {
        let until = Instant::now() + limit;
        loop {
            let frame = match self
                .request
                .recv(until.saturating_duration_since(Instant::now()))
                .await
            {
                Ok(frame) => frame,
                Err(error)
                    if self.link.is_some()
                        && self.request.client.link_lost.load(Ordering::Acquire)
                        && !error.is::<tokio::time::error::Elapsed>() =>
                {
                    self.rejoin(until).await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if self.link.is_none() {
                return Ok(frame);
            }
            let Frame::InferPart { id, seq, part } = frame else {
                anyhow::bail!("original inference result unavailable");
            };
            anyhow::ensure!(
                id == self.request.id && self.through.checked_add(1) == Some(seq),
                "noncontiguous inference stream"
            );
            self.through = seq;
            self.answer = None;
            // Persist before exposing a tool callback or acknowledging the end.
            // A prefix is evidence, not a durable provider replay instruction.
            let step = match &part {
                Part::Callback { .. } => Some(InferenceStep::Callback),
                Part::End { .. } => Some(InferenceStep::Finished),
                Part::Event { .. } if seq.is_multiple_of(256) => Some(InferenceStep::Prefix),
                _ => None,
            };
            if let Some(step) = step {
                self.cursor.record(seq, step)?;
            }
            // Batch small deltas. A join also carries the exact cursor, so
            // losing an ACK never requires repeating a visible event.
            if seq.is_multiple_of(16) || !matches!(part, Part::Event { .. }) {
                self.ack();
            }
            return Ok(part.frame(id));
        }
    }

    pub(super) async fn recv(&mut self, limit: Duration) -> Result<Frame> {
        self.read(limit)
            .await
            .context("hosted turn outcome unknown: inference worker disconnected or silent")
    }

    pub(super) async fn callback(
        &mut self,
        mut waiter: AbortOnDropHandle<Option<NativeToolResult>>,
    ) -> Result<Option<NativeToolResult>> {
        // While the tool runs the provider must be waiting for this exact
        // receipt. Still service reconnections, without yielding another call.
        tokio::select! {
            biased;
            result = &mut waiter => Ok(result?),
            unexpected = self.read(inference::CALLBACK_LIMIT) => {
                unexpected?;
                anyhow::bail!("inference ended during a pending callback")
            }
        }
    }

    pub(super) fn send_receipt(
        &mut self,
        request_id: String,
        content: String,
        is_error: bool,
    ) -> Result<()> {
        if self.link.is_none() {
            return self.request.send_receipt(request_id, content, is_error);
        }
        self.cursor.record(self.through, InferenceStep::Answer)?;
        self.answer = Some(Answer {
            request_id,
            content,
            is_error,
        });
        self.ack();
        Ok(())
    }
}
