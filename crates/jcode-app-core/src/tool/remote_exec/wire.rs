//! A socket has one negotiated codec. Never try the other decoder on failure:
//! a partial frame could otherwise look like a fresh request or a receipt.
//! Both codecs produce the same Frame for admission and response routing.
use super::*;
use crate::message::StreamEvent;
use jcode_form_wire::{Channel, HEADER_LEN, Tag, decode_header, encode_header};
use jcode_serverless::gateway::WorkerCapabilities;
use tokio::io::AsyncReadExt;

#[cfg(test)]
mod tests;

const MAX_FRAME: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Wire {
    Json,
    FormV1,
}

impl Wire {
    pub(super) fn negotiated(form_v1: bool) -> Self {
        if form_v1 { Self::FormV1 } else { Self::Json }
    }

    /// Both HTTP clients offer form.v1. Absence of an acknowledgement is
    /// legacy JSON. Mixed, duplicate and unknown selections are not an ACK.
    pub(super) fn acknowledge(&mut self, value: &[u8]) -> Result<()> {
        anyhow::ensure!(
            *self == Self::Json && value == WorkerCapabilities::FORM_V1.as_bytes(),
            "invalid worker wire acknowledgement"
        );
        *self = Self::FormV1;
        Ok(())
    }

    pub(super) fn encode(self, frame: &Frame, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        match self {
            Self::Json => {
                serde_json::to_writer(&mut *out, frame).context("serialize worker frame")?;
                out.push(b'\n');
            }
            Self::FormV1 => {
                out.resize(HEADER_LEN, 0);
                let tag = encode_payload(frame, out).context("serialize worker frame")?;
                let header = encode_header(tag, out.len() - HEADER_LEN)?;
                out[..HEADER_LEN].copy_from_slice(&header);
            }
        }
        anyhow::ensure!(out.len() <= MAX_FRAME, "oversized worker frame");
        Ok(())
    }

    pub(super) async fn read<R: AsyncRead + Unpin>(
        self,
        reader: &mut BufReader<R>,
    ) -> Result<Option<Frame>> {
        match self {
            Self::Json => read_frame(reader).await,
            Self::FormV1 => {
                // EOF is clean only between frames, never partway through a header.
                if reader.fill_buf().await?.is_empty() {
                    return Ok(None);
                }
                let mut header = [0; HEADER_LEN];
                reader.read_exact(&mut header).await?;
                let (tag, len) = decode_header(header, Channel::Worker, MAX_FRAME - HEADER_LEN)?;
                decode_payload(reader, tag, len).await.map(Some)
            }
        }
    }
}

/// Do not interpret a valid JSON prefix from a dropped connection as a receipt.
pub(super) async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<Frame>> {
    let mut line = Vec::new();
    let bytes = reader
        .take(MAX_FRAME as u64)
        .read_until(b'\n', &mut line)
        .await?;
    if bytes == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        anyhow::ensure!(bytes < MAX_FRAME, "oversized worker frame");
        // Only a transport loss may trigger a separate receipt lookup. A
        // full malformed frame or an oversized prefix remains a protocol error.
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    json(&line).map(Some)
}

// No tool data, provider input or grant values in parser diagnostics.
fn json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("invalid worker frame"))
}

/// Every compact payload starts with a big-endian u64 request ID. The v1
/// tuples keep serde's existing value/path semantics without field names.
/// Raw text follows its envelope without quoting or newline escaping.
fn encode_payload(frame: &Frame, out: &mut Vec<u8>) -> Result<Tag> {
    if let Frame::InferEvent {
        id,
        event,
        input_includes_cache: None,
    } = frame
    {
        let delta = match event.as_ref() {
            StreamEvent::TextDelta(s) => Some((Tag::InferText, s)),
            StreamEvent::ToolInputDelta(s) => Some((Tag::InferInput, s)),
            StreamEvent::ThinkingDelta(s) => Some((Tag::InferThinking, s)),
            StreamEvent::ThinkingSignatureDelta(s) => Some((Tag::InferSignature, s)),
            _ => None,
        };
        if let Some((tag, text)) = delta {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(text.as_bytes());
            return Ok(tag);
        }
    }
    Ok(match frame {
        Frame::EnvPing { id } | Frame::EnvPong { id } | Frame::Cancel { id } => {
            out.extend_from_slice(&id.to_be_bytes());
            match frame {
                Frame::EnvPing { .. } => Tag::Ping,
                Frame::EnvPong { .. } => Tag::Pong,
                _ => Tag::Cancel,
            }
        }
        Frame::OutputChunk { id, stream, data }
            if matches!(stream.as_str(), "stdout" | "stderr") =>
        {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(data.as_bytes());
            if stream == "stdout" {
                Tag::Stdout
            } else {
                Tag::Stderr
            }
        }
        // Preserve the original compact tuple. Handoff calls use the full JSON schema.
        Frame::Call {
            outer_handoff: false,
            id,
            name,
            input,
            session_id,
            message_id,
            tool_call_id,
            working_dir,
            bash_terminal_v1,
        } => {
            out.extend_from_slice(&id.to_be_bytes());
            serde_json::to_writer(
                out,
                &(
                    name,
                    input,
                    session_id,
                    message_id,
                    tool_call_id,
                    working_dir,
                    bash_terminal_v1,
                ),
            )?;
            Tag::Call
        }
        Frame::Result {
            id,
            output,
            title,
            metadata,
            images,
            error,
        } => {
            out.extend_from_slice(&id.to_be_bytes());
            let plain = title.is_none() && metadata.is_none() && images.is_empty();
            if plain && error.is_none() {
                out.extend_from_slice(output.as_bytes());
                Tag::Result
            } else if plain
                && output.is_empty()
                && let Some(error) = error
            {
                out.extend_from_slice(error.as_bytes());
                Tag::Error
            } else {
                // Rich receipts retain titles, exit status, media and partial
                // output even when the operation also reported an error.
                let offset = out.len();
                out.extend_from_slice(&[0; 4]);
                serde_json::to_writer(&mut *out, &(title, metadata, images, error))?;
                let size = u32::try_from(out.len() - offset - 4)?;
                out[offset..offset + 4].copy_from_slice(&size.to_be_bytes());
                out.extend_from_slice(output.as_bytes());
                Tag::Receipt
            }
        }
        _ => {
            // Less common hooks, probes, inference events and callbacks keep
            // their complete schemas inside an explicit, length-delimited tag.
            serde_json::to_writer(out, frame)?;
            Tag::WorkerJson
        }
    })
}

/// Grow large frames with bytes actually received, not a peer's declaration.
async fn bytes<R: AsyncRead + Unpin>(reader: &mut R, len: usize) -> Result<Vec<u8>> {
    const FAST_LIMIT: usize = 64 * 1024;
    if len <= FAST_LIMIT {
        let mut data = vec![0; len];
        reader.read_exact(&mut data).await?;
        return Ok(data);
    }
    let mut data = Vec::with_capacity(FAST_LIMIT);
    reader.take(len as u64).read_to_end(&mut data).await?;
    if data.len() != len {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok(data)
}

async fn text<R: AsyncRead + Unpin>(reader: &mut R, len: usize) -> Result<String> {
    String::from_utf8(bytes(reader, len).await?).map_err(|_| anyhow::anyhow!("invalid worker text"))
}

async fn decode_payload<R: AsyncRead + Unpin>(
    reader: &mut R,
    tag: Tag,
    len: usize,
) -> Result<Frame> {
    if tag == Tag::WorkerJson {
        return json(&bytes(reader, len).await?);
    }
    // The Form header check enforces the channel and tag-specific minima
    // before any field is read, including exactly 8 bytes for controls.
    let id = reader.read_u64().await?;
    anyhow::ensure!(id != 0, "invalid worker request ID");
    let len = len - 8;
    Ok(match tag {
        Tag::Ping => Frame::EnvPing { id },
        Tag::Pong => Frame::EnvPong { id },
        Tag::Cancel => Frame::Cancel { id },
        Tag::InferText | Tag::InferInput | Tag::InferThinking | Tag::InferSignature => {
            let data = text(reader, len).await?;
            let event = match tag {
                Tag::InferText => StreamEvent::TextDelta(data),
                Tag::InferInput => StreamEvent::ToolInputDelta(data),
                Tag::InferThinking => StreamEvent::ThinkingDelta(data),
                Tag::InferSignature => StreamEvent::ThinkingSignatureDelta(data),
                _ => unreachable!(),
            };
            Frame::InferEvent {
                id,
                event: Box::new(event),
                input_includes_cache: None,
            }
        }
        Tag::Stdout | Tag::Stderr => Frame::OutputChunk {
            id,
            stream: if tag == Tag::Stdout {
                "stdout"
            } else {
                "stderr"
            }
            .into(),
            data: text(reader, len).await?,
        },
        Tag::Call => {
            let (name, input, session_id, message_id, tool_call_id, working_dir, bash_terminal_v1) =
                json(&bytes(reader, len).await?)?;
            Frame::Call {
                outer_handoff: false,
                id,
                name,
                input,
                session_id,
                message_id,
                tool_call_id,
                working_dir,
                bash_terminal_v1,
            }
        }
        Tag::Result | Tag::Error | Tag::Receipt => {
            let mut remaining = len;
            let (title, metadata, images, error) = if tag == Tag::Receipt {
                let size = reader.read_u32().await? as usize;
                anyhow::ensure!(size <= len - 4, "invalid worker receipt length");
                remaining -= 4 + size;
                json(&bytes(reader, size).await?)?
            } else {
                (None, None, Vec::new(), None)
            };
            let data = text(reader, remaining).await?;
            let (output, error) = if tag == Tag::Error {
                (String::new(), Some(data))
            } else {
                (data, error)
            };
            Frame::Result {
                id,
                output,
                title,
                metadata,
                images,
                error,
            }
        }
        _ => anyhow::bail!("invalid worker tag"),
    })
}
