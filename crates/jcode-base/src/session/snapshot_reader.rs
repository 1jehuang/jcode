//! Bounded input for the large, compact JSON snapshots Jcode writes.
//!
//! Most of a snapshot is its array of messages. Reading the entire file and
//! then collecting owned raw JSON for every element can make two extra copies
//! of that array on top of the decoded transcript. Instead, lend complete
//! records from a rolling window to the parallel decoder. Serde still parses
//! every JSON value, including the surrounding struct with an empty array.
//! Unsupported layouts and errors return to the ordinary loader, including
//! its strict-read vs. backup recovery policy. No partial reads escape.

use super::StoredMessage;
use super::parallel_messages::DiskDecoder;
use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use std::io::{Read, Seek};
use std::path::Path;

const WINDOW: usize = 8 * 1024 * 1024;
const MIN_BYTES: u64 = (2 * WINDOW) as u64;
const ARRAY: &[u8] = br#","messages":["#;

pub(super) fn load<T: DeserializeOwned>(path: &Path, len: u64) -> Option<(T, Vec<StoredMessage>)> {
    load_with(path, len, |_| {})
}

pub(super) fn load_with<T: DeserializeOwned>(
    path: &Path,
    len: u64,
    mut on_batch: impl FnMut(&mut [StoredMessage]),
) -> Option<(T, Vec<StoredMessage>)> {
    if len < MIN_BYTES {
        return None;
    }
    // This path is speculative. The caller retries from disk with the
    // ordinary loader, which owns strict reads and backup recovery.
    let Ok(file) = std::fs::File::open(path) else {
        return None;
    };
    let decoder = DiskDecoder::new();
    let mut messages = Vec::new();
    let metadata = read(file, WINDOW, |records| {
        messages.extend(decoder.parse(records)?);
        on_batch(&mut messages);
        Ok(())
    });
    match metadata {
        Ok(snapshot) => Some((snapshot, messages)),
        Err(_) => None, // Discard every batch, including any already decoded.
    }
}

impl super::Session {
    /// Speculative mobile projection, never a restore or a save. Visit records
    /// singly without installing weak daemon hints. The visitor must keep its
    /// work private until the entire file and journal have been validated.
    /// Caller rejects duplicate IDs and any rows requiring image decay, and
    /// compares the same wire fingerprint as a full read. Unsupported input
    /// goes through load_from_path, including all repair and recovery paths.
    pub(crate) fn visit_mobile_snapshot(
        path: &Path,
        read_journal: impl FnOnce() -> Option<Vec<u8>>,
        mut visit: impl FnMut(StoredMessage) -> Option<()>,
    ) -> Option<(Self, Vec<u8>)> {
        let Ok(file) = std::fs::File::open(path) else {
            return None;
        };
        if !file.metadata().is_ok_and(|meta| meta.len() >= MIN_BYTES) {
            return None;
        }
        let Ok(mut header) = read::<Self>(file, 1024 * 1024, |batch| {
            for raw in batch {
                visit(serde_json::from_str(raw.get())?).context("requires full snapshot")?;
            }
            Ok(())
        }) else {
            return None;
        };
        if header.is_debug || !header.messages.is_empty() {
            return None;
        }
        // The snapshot may take seconds to decode. Select the complete,
        // bounded journal only after that scan, just like load_snapshot.
        let journal = read_journal()?;
        if !journal.is_empty() {
            for line in journal.strip_suffix(b"\n")?.split(|byte| *byte == b'\n') {
                let Ok(entry) = serde_json::from_slice::<super::journal::SessionJournalEntry>(line)
                else {
                    return None;
                };
                // Leave stale checkpoints and torn or glued entries to the
                // normal loader. Replay compatibility fields exactly as there.
                if entry.meta.updated_at <= header.updated_at || entry.meta.is_debug {
                    return None;
                }
                header.apply_journal_meta(entry.meta);
                header.replay_events.extend(entry.append_replay_events);
                for row in entry.append_messages {
                    visit(row)?;
                }
            }
        }
        // A missing title needs a search for the first visible user prompt.
        header.title.as_ref()?;
        if header.refresh_agent_model_overrides().is_err() {
            return None;
        }
        header.persist_state.transcript_stripped = true;
        Some((header, journal))
    }
}

pub(super) fn metadata<T: DeserializeOwned>(mut file: std::fs::File) -> anyhow::Result<T> {
    let len = file.metadata()?.len();
    if len >= MIN_BYTES {
        if let Ok(stub) = read(&mut file, WINDOW, |_| Ok(())) {
            return Ok(stub);
        }
        file.rewind()?;
    }
    let mut bytes = Vec::with_capacity(len.min(MIN_BYTES) as usize);
    file.read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn read<T: DeserializeOwned>(
    mut file: impl Read,
    window: usize,
    mut consume: impl FnMut(&[&RawValue]) -> Result<()>,
) -> Result<T> {
    let mut buf = Vec::with_capacity(window);
    file.by_ref().take(window as u64).read_to_end(&mut buf)?;
    let mut pos = buf[..buf.len().min(64 * 1024)]
        .windows(ARRAY.len())
        .position(|b| b == ARRAY)
        .context("snapshot has no leading message array")?
        + ARRAY.len();
    // Do not mistake a nested field, an escaped quote or a malformed prefix
    // for a top-level messages array. Closing just this array and the root
    // must produce a valid object with a required, empty messages field.
    #[derive(serde::Deserialize)]
    struct Prefix {
        #[serde(rename = "messages")]
        _messages: [(); 0],
    }
    let mut envelope = buf[..pos].to_vec();
    envelope.extend_from_slice(b"]}");
    serde_json::from_slice::<Prefix>(&envelope)?;
    envelope.truncate(pos);

    loop {
        let mut batch = Vec::new();
        let mut complete = false;
        while let Some(first) = buf.get(pos) {
            // Only the canonical array of objects uses this fast path. In
            // particular we must not accept a trailing comma or missing item.
            if *first != b'{' {
                bail!("expected a message object");
            }
            let mut stream =
                serde_json::Deserializer::from_slice(&buf[pos..]).into_iter::<&RawValue>();
            let record = match stream.next().context("missing message object")? {
                Ok(record) => record,
                Err(e) if e.is_eof() => break,
                Err(e) => return Err(e.into()),
            };
            let end = pos + stream.byte_offset();
            let Some(separator) = buf.get(end) else { break };
            batch.push(record);
            match separator {
                b',' => pos = end + 1,
                b']' => {
                    pos = end;
                    complete = true;
                    break;
                }
                _ => bail!("invalid message separator"),
            }
        }
        if !batch.is_empty() {
            consume(&batch)?;
        }
        if complete {
            envelope.extend_from_slice(&buf[pos..]);
            drop(buf);
            file.read_to_end(&mut envelope)?;
            return Ok(serde_json::from_str(std::str::from_utf8(&envelope)?)?);
        }
        // Keep only the partial record. Grow geometrically when a single
        // record is larger than a window so we never rescan it quadratically.
        buf.drain(..pos);
        pos = 0;
        let more = window.max(buf.len());
        if file.by_ref().take(more as u64).read_to_end(&mut buf)? == 0 {
            bail!("truncated message array");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Envelope {
        id: String,
        messages: Vec<StoredMessage>,
        tail: String,
    }

    fn parse(input: &[u8], window: usize) -> Result<Envelope> {
        let mut messages = Vec::new();
        let decoder = DiskDecoder::new();
        let mut snapshot: Envelope = read(input, window, |batch| {
            messages.extend(decoder.parse(batch)?);
            Ok(())
        })?;
        assert!(snapshot.messages.is_empty());
        snapshot.messages = messages;
        Ok(snapshot)
    }

    fn message(i: usize, text: &str) -> String {
        serde_json::json!({
            "id": format!("msg{i}"), "role": "user", "content": [{"type":"text","text":text}]
        })
        .to_string()
    }

    #[test]
    fn every_record_boundary_matches_unwindowed_serde() {
        let value = message(0, "\"},{\"messages\":[{\"a\":\"]\"}] \\ 😀\n終");
        let second = message(1, "[escaped] \\ \" λ\t ");
        let json =
            format!(r#"{{"id":"s","messages":[{value},{second},{value}],"tail":"trailing 🎯"}}"#);
        let expected: Envelope = serde_json::from_str(&json).unwrap();
        let expected_messages = serde_json::to_string(&expected.messages).unwrap();
        for window in 32..=json.len() + 1 {
            let got =
                parse(json.as_bytes(), window).unwrap_or_else(|e| panic!("window={window}: {e}"));
            assert_eq!(got.id, expected.id);
            assert_eq!(got.tail, expected.tail);
            assert_eq!(
                serde_json::to_string(&got.messages).unwrap(),
                expected_messages
            );
        }
    }

    #[test]
    fn malformed_or_noncanonical_input_cannot_yield_a_partial_snapshot() {
        let first = message(0, &"x".repeat(4096));
        let good = format!(r#"{{"id":"s","messages":[{first}],"tail":"ok"}}"#);
        assert!(parse(good.as_bytes(), 64).is_ok());
        for text in [
            good.replace("],\"tail\"", ",],\"tail\""),
            good.replace("],\"tail\"", ",{}],\"tail\""),
            good.replace("],\"tail\"", ",,{}],\"tail\""),
            good.replace("],\"tail\"", "{}],\"tail\""),
            good.replace("],\"tail\"", "],\"messages\":[],\"tail\""),
            good[..good.len() - 20].to_string(),
            good[..good.len() - 1].to_string(),
            format!("{good} false"),
            format!(r#"{{"nested":{good},"id":"s","messages":[],"tail":"ok"}}"#),
        ] {
            assert!(parse(text.as_bytes(), 64).is_err());
        }
        let mut invalid = good.into_bytes();
        invalid[1024] = 0xff;
        assert!(parse(&invalid, 64).is_err());
    }

    #[test]
    fn metadata_scan_never_collects_the_full_array() {
        let record = message(0, &"v".repeat(500));
        let json = format!(
            r#"{{"id":"s","messages":[{}],"tail":"ok"}}"#,
            vec![&*record; 200].join(",")
        );
        let mut count = 0;
        let result: Envelope = read(json.as_bytes(), 4096, |records| {
            assert!(records.len() < 10);
            count += records.len();
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 200);
        assert_eq!(result.tail, "ok");
        assert!(result.messages.is_empty());
    }
}
