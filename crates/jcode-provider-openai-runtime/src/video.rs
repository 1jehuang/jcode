//! Client-executed Responses video reads. Keep the original clips, decoder and
//! all replayed media scoped to a single completion, not the provider/session.
use super::*;
use anyhow::ensure;
use jcode_base::message::video::{self as media, Reader};
use jcode_message_types::{ContentBlock, Role};
use jcode_provider_openai::request::video_id;
use serde_json::json;

const MAX_CALLS: usize = 24;
const REPLAY_BUDGET: usize = 40 * 1024 * 1024;
const LIMIT: &str = "Video read budget exhausted. Try a shorter clip or a narrower question.";
pub(super) use media::{PREVIEW, PREVIEW_OMITTED};

#[derive(Default)]
pub(super) struct Preview {
    pub sampled: bool,
    pub omitted: bool,
}

struct Clip {
    mime: String,
    data: String,
    required: bool,
}

pub(super) struct Turn {
    reader: Arc<dyn Reader>,
    clips: HashMap<String, Clip>,
    pub(super) preview: bool,
}

impl Turn {
    pub(super) fn attach(
        request: &mut Value,
        messages: &[ChatMessage],
        oauth: bool,
        tenant: bool,
    ) -> Result<Option<Self>> {
        let mut clips = HashMap::new();
        // Responses splits tool results from their attachments. Keep the
        // latest direct user input mandatory by clip ID, even when an old
        // copy occurs earlier or a hidden reminder follows the prompt.
        let latest_direct = messages.iter().rposition(|m| {
            m.role == Role::User
                && !m
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
                && (!m.is_internal_system_reminder()
                    || m.content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Video { .. })))
        });
        for (index, message) in messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == Role::User)
        {
            for block in &message.content {
                let ContentBlock::Video { media_type, data } = block else {
                    continue;
                };
                let model = openai_request_model(request);
                if !media::astra(&model) {
                    return Err(media::unsupported(&model));
                }
                media::validate(media_type, data)?;
                let clip = clips.entry(video_id(data)).or_insert_with(|| Clip {
                    mime: media_type.clone(),
                    data: data.clone(),
                    required: false,
                });
                clip.required |= Some(index) == latest_direct;
            }
        }
        if clips.is_empty() {
            return Ok(None);
        }
        // Capture the submitter before spawning the transport. A gateway
        // without a bound client must never fall back to its own filesystem.
        let reader: Arc<dyn Reader> = if tenant {
            media::SUBMITTER.try_with(Arc::clone)
                .context("Video needs a connected Jcode client with video support. Update the client and reconnect.")?
        } else {
            Arc::new(media::Local)
        };
        if !oauth {
            request["tools"]
                .as_array_mut()
                .context("Missing Responses tools")?
                .push(json!({"type":"video_read", "execution":"client"}));
        }
        Ok(Some(Self {
            reader,
            clips,
            preview: oauth,
        }))
    }

    fn resolve(&self, item: &Value) -> Result<&Clip> {
        ensure!(
            item["execution"] == "client" && item.get("file_id").is_none(),
            "Invalid video execution mode"
        );
        item["video_id"]
            .as_str()
            .and_then(|id| self.clips.get(id))
            .context("Unknown video reference in OpenAI response")
    }

    /// The Codex endpoint rejects video_read. Replace only the reference at
    /// its original position, never rebadge the video itself as an image.
    pub(super) async fn render_preview(&self, request: &mut Value) -> Result<Preview> {
        let mut status = Preview::default();
        let mut remaining = REPLAY_BUDGET;
        for message in request["input"]
            .as_array_mut()
            .context("Missing Responses input")?
        {
            if message["role"] != "user" {
                continue;
            }
            let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            if !parts.iter().any(|p| p["type"] == "input_video_reference") {
                continue;
            }
            for part in std::mem::take(parts) {
                if part["type"] != "input_video_reference" {
                    parts.push(part);
                    continue;
                }
                let clip = self.resolve(&part)?;
                let frames = match self.reader.sample(&clip.mime, &clip.data, None).await {
                    Ok(Value::Array(frames)) => frames,
                    Ok(_) => anyhow::bail!("Could not sample video preview"),
                    Err(err) if !clip.required && err.is::<media::PreviewUnavailable>() => {
                        parts.push(json!({"type":"input_text", "text":"[Video preview unavailable. This preview contains no frames or audio.]"}));
                        status.omitted = true;
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                ensure!((1..=12).contains(&frames.len()), "Invalid video preview");
                status.sampled = true;
                parts.push(json!({"type":"input_text", "text":format!("[{PREVIEW}. {} frames follow.]", frames.len())}));
                for mut frame in frames {
                    let timestamp = frame["timestamp_seconds"]
                        .as_f64()
                        .context("Missing preview timestamp")?;
                    let url = frame["image_url"].take();
                    let size = url.as_str().context("Missing preview image")?.len();
                    remaining = remaining.checked_sub(size).context(LIMIT)?;
                    parts.push(json!({"type":"input_text", "text":format!("[{timestamp:.3}s]")}));
                    let mut image = json!({"type":"input_image"});
                    image["image_url"] = url;
                    parts.push(image);
                }
                parts.push(json!({"type":"input_text", "text":"[End of sampled video]"}));
            }
        }
        Ok(status)
    }
}

fn is_call(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some("video_metadata_call" | "video_read_call")
    )
}

/// Per-attempt state. A retry starts with clean input and no dangling calls.
#[derive(Default)]
pub(super) struct Exchange {
    calls: HashSet<String>,
    bytes: usize,
    totals: [Option<u64>; 4],
    pub(super) pending: Option<Vec<Value>>,
}

impl Exchange {
    // The agent consumes cumulative counters for a single streamed completion.
    pub(super) fn observe(&mut self, event: &mut StreamEvent) {
        if let StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        } = event
        {
            for (total, value) in self.totals.iter_mut().zip([
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            ]) {
                if let Some(count) = *value {
                    *total = Some(total.map_or(count, |prior| prior.saturating_add(count)));
                }
                *value = *total;
            }
        }
    }

    pub(super) fn needs_read(&mut self, output: Option<Vec<Value>>) -> bool {
        self.pending = output.filter(|items| items.iter().any(is_call));
        self.pending.is_some()
    }

    pub(super) async fn append(&mut self, turn: &Turn, request: &mut Value) -> Result<()> {
        let items = self.pending.take().context("Missing video call")?;
        // parallel_tool_calls is false. A simultaneous ordinary function call
        // would require an answer from the agent loop before any continuation.
        ensure!(
            !items.iter().any(|i| matches!(
                i["type"].as_str(),
                Some("function_call" | "custom_tool_call")
            )),
            "OpenAI combined video reads and local tools unexpectedly"
        );
        let mut results = Vec::new();
        for item in items.iter().filter(|i| is_call(i)) {
            ensure!(
                self.calls.len() < MAX_CALLS && self.bytes < REPLAY_BUDGET,
                LIMIT
            );
            let call = item["call_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .context("Missing video call ID")?;
            ensure!(self.calls.insert(call.into()), "Duplicate video call ID");
            let Clip { mime, data, .. } = turn.resolve(item)?;
            let mut reply =
                json!({"type":"video_metadata_call_output", "execution":"client", "call_id":call});
            if item["type"] == "video_read_call" {
                ensure!(item["status"] == "completed", "Incomplete video read");
                reply["type"] = "video_read_call_output".into();
                reply["status"] = "completed".into();
            }
            let output = turn.reader.sample(mime, data, Some(item)).await?;
            if item["type"] == "video_metadata_call" {
                ensure!(media::valid_metadata(&output), media::METADATA_ERROR);
            } else {
                ensure!(
                    output.is_object() || output.is_string(),
                    "Invalid video reader output"
                );
            }
            // The bounded reader produces only inline images, audio or a small
            // diagnostic. Do not serialize a second multi-MiB copy to count it.
            let frame_bytes = output["frames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["image_url"].as_str())
                .map(str::len)
                .sum::<usize>();
            self.bytes += frame_bytes + output["audio"]["audio_url"].as_str().map_or(0, str::len);
            ensure!(self.bytes <= REPLAY_BUDGET, LIMIT);
            reply["output"] = output;
            results.push(reply);
        }
        // Stateless Responses requires the *entire* ordered output (including
        // encrypted reasoning, compression and timing), then results in order.
        let input = request["input"]
            .as_array_mut()
            .context("Missing Responses input")?;
        input.extend(items);
        input.extend(results);
        Ok(())
    }
}
