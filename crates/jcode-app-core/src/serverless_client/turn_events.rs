use super::{ProgressOffset, ProgressSender};
use anyhow::{Context, Result};
use jcode_form_wire::{self as wire, Format, Turn};
use jcode_provider_core::{ExecutionEnvironment, SessionApiCost};
use jcode_serverless::gateway::{LiveTurnEvent, LiveTurnProgress, MAX_BODY_BYTES};
use std::io;
use std::time::Duration;

/// Read a streaming turn response: forward live progress, then return the
/// terminal event's status and body, identical to a non-streaming reply.
pub(super) async fn read_turn_events(
    body: impl futures::io::AsyncRead + Unpin,
    mut progress: Option<&ProgressSender>,
    observed: &mut bool,
    offset: &mut ProgressOffset,
    sync_vault: impl std::future::Future<Output = ()>,
    can_lookup: bool,
    format: Format,
) -> Result<(reqwest::StatusCode, String)> {
    use futures::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

    #[derive(serde::Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Event {
        Progress {
            runtime: Option<serde_json::Value>,
            text: Option<String>,
            served_account: Option<String>,
            served_model: Option<String>,
            execution_machine: Option<String>,
            #[serde(
                default,
                deserialize_with = "jcode_provider_core::deserialize_execution_environments"
            )]
            execution_environments: Option<Vec<ExecutionEnvironment>>,
            #[serde(
                default,
                deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
            )]
            session_api_cost: Option<SessionApiCost>,
            #[serde(default)]
            seq: u64,
            #[serde(default)]
            vault_sync_requested: bool,
            #[serde(default)]
            silent_video_preview: bool,
            #[serde(default)]
            video_preview_omitted: bool,
            #[serde(default)]
            committed: bool,
            #[serde(default)]
            events: Vec<serde_json::Value>,
            worker_live:
                Option<std::collections::BTreeMap<String, crate::protocol::SwarmLiveStatus>>,
            input_tokens: Option<u64>,
            output_tokens: Option<u64>,
        },
        End {
            status: String,
            body: String,
        },
        #[serde(skip)]
        Compact {
            text: String,
            event: Option<LiveTurnEvent>,
        },
        #[serde(other)]
        Unknown,
    }

    // One data line per gateway frame. Wait for a complete blank-line
    // delimiter (LF or CRLF) before trusting an end event or handoff token.
    let mut reader = BufReader::new(body);
    let mut buffer = String::new();
    let mut payload = Vec::new();
    let mut pending = None;
    let mut sync_vault = Some(sync_vault);
    loop {
        buffer.clear();
        // The gateway sends a heartbeat every 15s even during long tools.
        // A lost route can leave TCP open without delivering EOF or an error.
        let read = async {
            if format == Format::Sse {
                reader.read_line(&mut buffer).await?;
                return Ok::<_, io::Error>(None);
            }
            let mut header = [0; wire::HEADER_LEN];
            reader.read_exact(&mut header).await?;
            let (tag, len) = wire::decode_header(header, wire::Channel::Turn, MAX_BODY_BYTES)?;
            // Don't reserve a large peer-declared payload on the header alone.
            payload.clear();
            if (&mut reader)
                .take(len as u64)
                .read_to_end(&mut payload)
                .await?
                != len
            {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(Some(tag))
        };
        let tag = if can_lookup {
            tokio::time::timeout(Duration::from_secs(60), read)
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        } else {
            read.await
        }
        .context("hosted turn outcome unknown: turn stream interrupted")?;
        let event = if let Some(tag) = tag {
            match wire::turn(tag, &payload).context("hosted turn outcome unknown: invalid frame")? {
                Turn::Heartbeat => continue,
                Turn::Plain(text) => Event::Compact {
                    text: text.into(),
                    event: None,
                },
                Turn::Text { text, legacy } => Event::Compact {
                    text: if legacy { text.into() } else { String::new() },
                    event: Some(LiveTurnEvent::Text { text: text.into() }),
                },
                Turn::Reasoning(text) => Event::Compact {
                    text: String::new(),
                    event: Some(LiveTurnEvent::Reasoning { text: text.into() }),
                },
                Turn::End { status, body } => Event::End {
                    status: status.into(),
                    body: body.into(),
                },
                Turn::Progress(bytes) => {
                    let Ok(event @ Event::Progress { .. }) = serde_json::from_slice(bytes) else {
                        return Err(io::Error::from(io::ErrorKind::InvalidData))
                            .context("hosted turn outcome unknown: invalid progress frame");
                    };
                    event
                }
            }
        } else {
            // A close-delimited response can end mid-JSON without an I/O error.
            // Never parse a partial last line as an event or a terminal delimiter.
            let Some(line) = buffer.strip_suffix('\n') else {
                break;
            };
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(data) = line.strip_prefix("data:") {
                anyhow::ensure!(
                    pending.is_none(),
                    "hosted turn outcome unknown: ambiguous turn event"
                );
                pending = Some(
                    serde_json::from_str::<Event>(data)
                        .context("hosted turn outcome unknown: malformed turn event")?,
                );
            }
            if !line.is_empty() {
                continue;
            }
            let Some(event) = pending.take() else {
                continue;
            };
            event
        };
        let (frame, workers_changed, vault_sync_requested) = match event {
            Event::Compact { text, event } => (
                LiveTurnProgress {
                    text,
                    events: event.into_iter().collect(),
                    ..Default::default()
                },
                false,
                false,
            ),
            Event::Progress {
                runtime,
                text,
                served_account,
                served_model,
                execution_machine,
                execution_environments,
                session_api_cost,
                seq,
                vault_sync_requested,
                silent_video_preview,
                video_preview_omitted,
                committed,
                events,
                worker_live,
                input_tokens,
                output_tokens,
            } => {
                // Keep counters for the work/replay fence, never settlement.
                // A sparse delta may already describe the next request.
                let mut frame = jcode_serverless::gateway::LiveTurnProgress {
                    // A newer display schema must not lose work in this frame.
                    runtime: runtime.and_then(|r| match serde_json::from_value(r) {
                        Ok(notice) => Some(notice),
                        Err(_) => {
                            crate::logging::warn("Ignoring an unreadable Cloud runtime notice");
                            None
                        }
                    }),
                    served_account,
                    served_model,
                    execution_machine,
                    execution_environments,
                    session_api_cost,
                    seq,
                    committed,
                    silent_video_preview,
                    video_preview_omitted,
                    input_tokens,
                    output_tokens,
                    ..Default::default()
                };
                let workers_changed = worker_live.is_some();
                if let Some(workers) = worker_live {
                    frame.worker_live = workers;
                }
                if let Some(text) = text {
                    frame.text = text;
                }
                // A new or malformed display event may represent work the
                // client cannot render. It is not permission to resubmit.
                for item in events {
                    match serde_json::from_value(item) {
                        Ok(event) => frame.events.push(event),
                        Err(_) => {
                            offset.skip_event();
                            *observed = true;
                        }
                    }
                }
                (frame, workers_changed, vault_sync_requested)
            }
            Event::End { status, body } => {
                let code = status
                    .split_once(' ')
                    .map_or(status.as_str(), |(code, _)| code);
                let code = reqwest::StatusCode::from_bytes(code.as_bytes())
                    .context("hosted turn outcome unknown: malformed turn status")?;
                anyhow::ensure!(
                    (status == code.as_str() || status == code.to_string())
                        && !body.trim().is_empty(),
                    "hosted turn outcome unknown: malformed terminal event"
                );
                return Ok((code, body));
            }
            Event::Unknown => {
                *observed = true;
                continue;
            }
        };
        *observed = *observed || frame.observed_work();
        // Count only fully delimited frames, even for a caller that
        // consumes the stream without a display subscriber.
        let delta = offset.delta(frame, workers_changed);
        if let Some(sender) = progress
            && sender.send(delta).await.is_err()
        {
            // The display is gone. Still consume the authoritative
            // stream through vault sync and the terminal receipt.
            progress = None;
        }
        // Only the live, fully delimited progress frame can request sync.
        // Receipts, polled progress, end events and tool text cannot.
        if vault_sync_requested
            && *observed
            && let Some(sync) = sync_vault.take()
        {
            sync.await;
        }
    }
    Err(io::Error::from(io::ErrorKind::UnexpectedEof))
        .context("hosted turn outcome unknown: turn stream ended without a result")
}
