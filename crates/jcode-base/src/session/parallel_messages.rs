//! Parallel deserialization of a session's `messages` array.
//!
//! Resume parses the whole snapshot on the reconnect critical path, and the
//! `messages` array is nearly all of it (35 of 36 MB for a long session).
//! serde_json parses on one thread, so this first scans the array into
//! raw records (a fast pass) and then deserializes the
//! elements on a few threads. The on-disk format is unchanged.
//!
//! The generic serde path owns one batch of raw records to support readers
//! and `from_value`. The large snapshot reader lends records directly from
//! its input buffer. Both paths decode in order and use the same sharing rules.

use jcode_message_types::WeakSharedContent;
use jcode_session_types::StoredMessage;
use serde::de::{Deserializer, Error as _, SeqAccess, Visitor};
use serde_json::value::RawValue;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Mutex, OnceLock};

/// Below this many ordinary messages, threading costs more than it saves.
const PARALLEL_MIN_MESSAGES: usize = 512;
const MAX_THREADS: usize = 8;
// The input file, raw records and decoded strings would otherwise all be
// resident together. Flush the raw batch at this many bytes, plus at
// most one record. A short final batch still shares with other snapshots.
const RAW_BATCH_BYTES: usize = 16 * 1024 * 1024;
const RAW_BATCH_RECORDS: usize = 64 * 1024;

// Forks persist complete, independent transcripts. On reload the daemon can
// otherwise allocate the same multi-MiB prefix once per attached fork. Only
// index substantial records and keep neither message IDs nor payloads alive.
const MIN_SHARED_RECORD_BYTES: usize = 512;
const MIN_SHARED_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
// One long session can hold over 65,000 substantial records, so a cap near that
// let whichever fork loaded first shut every other one out. An entry is a hash
// and a weak pointer: a full index is tens of MiB, but only while the live
// transcripts it deduplicates are many times larger.
const MAX_SHARED_RECORDS: usize = 1024 * 1024;
static DAEMON_CONTENTS: OnceLock<SnapshotContents> = OnceLock::new();

/// Opt in only in the local daemon, not in short-lived tools or hosted runtimes.
pub fn enable_daemon_snapshot_sharing() {
    DAEMON_CONTENTS.get_or_init(SnapshotContents::default);
}

#[derive(Default)]
struct SnapshotContents {
    keys: RandomState,
    entries: Mutex<HashMap<u64, WeakSharedContent>>,
}

impl SnapshotContents {
    fn prune(&self) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, content| content.is_live());
        // `retain` keeps the table. Release it once most sessions have closed.
        if entries.capacity() / 4 > entries.len() {
            entries.shrink_to_fit();
        }
    }

    fn share(&self, message: &mut StoredMessage) {
        let key = self.keys.hash_one(&message.id);
        let candidate = {
            let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = entries.get(&key).filter(|entry| entry.is_live()) {
                entry.clone()
            } else {
                // Replacing a dead entry never grows a full index.
                if entries.len() < MAX_SHARED_RECORDS || entries.contains_key(&key) {
                    entries.insert(key, message.content.downgrade());
                }
                return;
            }
        };
        // A collision or divergent edit only costs a missed optimization.
        // Never compare or free a potentially large payload under the lock.
        candidate.share_if_identical(&mut message.content);
    }
}

pub(crate) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<StoredMessage>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_seq(RawSeqVisitor(DAEMON_CONTENTS.get()))
}

struct RawSeqVisitor<'a>(Option<&'a SnapshotContents>);

impl<'de> Visitor<'de> for RawSeqVisitor<'_> {
    type Value = Vec<StoredMessage>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a sequence of stored messages")
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut raws = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(RAW_BATCH_RECORDS));
        let parallelism = OnceCell::new();
        let mut bytes = 0;
        let mut messages = Vec::new();
        let mut contents = None;
        while let Some(raw) = seq.next_element::<Box<RawValue>>()? {
            bytes += raw.get().len();
            raws.push(raw);
            if let Some(index) = self.0
                && contents.is_none()
                && bytes >= MIN_SHARED_SNAPSHOT_BYTES
            {
                index.prune();
                contents = Some(index);
            }
            if bytes >= RAW_BATCH_BYTES || raws.len() >= RAW_BATCH_RECORDS {
                messages.extend(
                    parse_raw_messages(&raws, contents, &parallelism).map_err(A::Error::custom)?,
                );
                raws.clear();
                bytes = 0;
            }
        }
        let tail = parse_raw_messages(&raws, contents, &parallelism).map_err(A::Error::custom)?;
        if messages.is_empty() {
            return Ok(tail);
        }
        messages.extend(tail);
        Ok(messages)
    }
}

fn parse_one(raw: &RawValue) -> Result<StoredMessage, serde_json::Error> {
    serde_json::from_str(raw.get())
}

/// One per large disk snapshot, not per batch. Metadata-only reads never
/// create this decoder or touch the daemon's content index.
pub(super) struct DiskDecoder {
    contents: Option<&'static SnapshotContents>,
    parallelism: OnceCell<usize>,
}

impl DiskDecoder {
    pub(super) fn new() -> Self {
        let contents = DAEMON_CONTENTS.get();
        if let Some(index) = contents {
            index.prune();
        }
        Self {
            contents,
            parallelism: OnceCell::new(),
        }
    }

    pub(super) fn parse(&self, records: &[&RawValue]) -> serde_json::Result<Vec<StoredMessage>> {
        parse_raw_messages(records, self.contents, &self.parallelism)
    }
}

fn parse_raw_messages<R: std::ops::Deref<Target = RawValue> + Sync>(
    raws: &[R],
    contents: Option<&SnapshotContents>,
    parallelism: &OnceCell<usize>,
) -> Result<Vec<StoredMessage>, serde_json::Error> {
    let parse = |raw: &RawValue| {
        let mut message = parse_one(raw)?;
        if raw.get().len() >= MIN_SHARED_RECORD_BYTES
            && let Some(contents) = contents
        {
            contents.share(&mut message);
        }
        Ok(message)
    };
    // Large snapshots can fill an entire batch with only a few dozen tool
    // outputs. Check topology once per load, never for ordinary short sessions.
    let threads = if raws.len() >= PARALLEL_MIN_MESSAGES
        || (contents.is_some() && raws.len() >= MAX_THREADS)
    {
        *parallelism.get_or_init(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(MAX_THREADS)
        })
    } else {
        1
    };
    if threads < 2 {
        return raws.iter().map(|raw| parse(raw)).collect();
    }
    let chunk = raws.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let handles: Vec<_> = raws
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|raw| parse(raw))
                        .collect::<Result<Vec<_>, _>>()
                })
            })
            .collect();
        let mut messages = Vec::with_capacity(raws.len());
        for handle in handles {
            match handle.join() {
                Ok(part) => messages.extend(part?),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        Ok(messages)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Holder {
        #[serde(deserialize_with = "super::deserialize")]
        messages: Vec<StoredMessage>,
    }

    fn message_json(i: usize) -> String {
        format!(
            r#"{{"id":"m{i}","role":"{}","content":[{{"type":"text","text":"hello \"{i}\" \u00e9"}}]}}"#,
            if i.is_multiple_of(2) {
                "user"
            } else {
                "assistant"
            }
        )
    }

    fn doc(n: usize) -> String {
        let items: Vec<String> = (0..n).map(message_json).collect();
        format!(r#"{{"messages":[{}]}}"#, items.join(","))
    }

    fn sequential(n: usize) -> Vec<StoredMessage> {
        (0..n)
            .map(|i| serde_json::from_str(&message_json(i)).unwrap())
            .collect()
    }

    fn ids(messages: &[StoredMessage]) -> Vec<String> {
        messages
            .iter()
            .map(|m| serde_json::to_string(m).unwrap())
            .collect()
    }

    fn daemon_parse(raw: &str, pool: &SnapshotContents) -> serde_json::Result<Vec<StoredMessage>> {
        let mut de = serde_json::Deserializer::from_str(raw);
        de.deserialize_seq(RawSeqVisitor(Some(pool)))
    }

    #[test]
    fn concurrent_disk_forks_share_only_identical_payloads_and_detach_on_edit() {
        let pool = SnapshotContents::default();
        let payload = "t".repeat(MIN_SHARED_SNAPSHOT_BYTES / PARALLEL_MIN_MESSAGES);
        let mut records: Vec<_> = (0..PARALLEL_MIN_MESSAGES)
            .map(|i| message_json(i).replace("hello", &payload))
            .collect();
        records.push(message_json(PARALLEL_MIN_MESSAGES));
        let parent = format!("[{}]", records.join(","));
        records[0] = records[0].replace("user", "assistant");
        records[1] = records[1].replace(&payload, &"x".repeat(payload.len()));
        let child = format!("[{}]", records.join(","));
        let (parent, mut fork) = std::thread::scope(|scope| {
            let first = scope.spawn(|| daemon_parse(&parent, &pool).unwrap());
            let second = daemon_parse(&child, &pool).unwrap();
            (first.join().unwrap(), second)
        });
        assert_eq!(
            ids(&fork),
            ids(&serde_json::from_str::<Vec<StoredMessage>>(&child).unwrap())
        );
        assert_ne!(parent[0].role, fork[0].role);
        for (i, (a, b)) in parent.iter().zip(&fork).enumerate() {
            assert_eq!(
                a.content.shares_storage_with(&b.content),
                i != 1 && i != PARALLEL_MIN_MESSAGES,
                "record {i}"
            );
        }
        fork[0].content.clear();
        assert_eq!(parent[0].content.len(), 1);
        drop((parent, fork));
        pool.prune();
        assert!(pool.entries.lock().unwrap().is_empty());
    }

    #[test]
    fn short_sessions_bypass_the_pool_and_a_full_pool_does_not_grow() {
        let pool = SnapshotContents::default();
        let record = message_json(0).replace("hello", &"x".repeat(MIN_SHARED_RECORD_BYTES));
        let mut parsed = daemon_parse(&format!("[{record}]"), &pool).unwrap();
        assert!(pool.entries.lock().unwrap().is_empty());
        let weak = parsed[0].content.downgrade();
        pool.entries
            .lock()
            .unwrap()
            .extend((0..MAX_SHARED_RECORDS as u64).map(|i| (i, weak.clone())));
        pool.share(&mut parsed[0]);
        assert_eq!(pool.entries.lock().unwrap().len(), MAX_SHARED_RECORDS);
        drop(parsed);
        assert!(!weak.is_live());
    }

    #[test]
    fn a_full_pool_replaces_dead_entries_and_releases_its_table() {
        let pool = SnapshotContents::default();
        let record = message_json(0).replace("hello", &"x".repeat(MIN_SHARED_RECORD_BYTES));
        let parse = || serde_json::from_str::<StoredMessage>(&record).unwrap();
        let (mut closed, mut live, mut fork) = (parse(), parse(), parse());
        pool.share(&mut closed);
        let weak = closed.content.downgrade();
        drop(closed);
        pool.entries
            .lock()
            .unwrap()
            .extend((0..MAX_SHARED_RECORDS as u64 - 1).map(|i| (i, weak.clone())));
        // The first load of this record is gone, but forks must still share.
        pool.share(&mut live);
        pool.share(&mut fork);
        assert!(live.content.shares_storage_with(&fork.content));
        pool.prune();
        let entries = pool.entries.lock().unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries.capacity() < 64);
    }

    #[test]
    fn one_long_session_does_not_stop_later_forks_from_sharing() {
        // Observed live: 67,740 substantial records in a single transcript.
        const LONG_SESSION: usize = 70_000;
        let pool = SnapshotContents::default();
        let record = |i: usize| {
            let raw = message_json(i).replace("hello", &"x".repeat(MIN_SHARED_RECORD_BYTES));
            serde_json::from_str::<StoredMessage>(&raw).unwrap()
        };
        let _long: Vec<_> = (0..LONG_SESSION)
            .map(|i| {
                let mut message = record(i);
                pool.share(&mut message);
                message
            })
            .collect();
        let (mut parent, mut fork) = (record(LONG_SESSION), record(LONG_SESSION));
        pool.share(&mut parent);
        pool.share(&mut fork);
        assert!(parent.content.shares_storage_with(&fork.content));
    }

    #[test]
    fn daemon_batches_keep_the_tail_and_reject_late_errors() {
        let pool = SnapshotContents::default();
        let first = message_json(0).replace("hello", &"x".repeat(RAW_BATCH_BYTES));
        let tail = message_json(1).replace("hello", &"y".repeat(MIN_SHARED_RECORD_BYTES));
        let raw = format!("[{first},{tail}]");
        let messages = daemon_parse(&raw, &pool).unwrap();
        assert_eq!(
            messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["m0", "m1"]
        );
        assert_eq!(pool.entries.lock().unwrap().len(), 2);
        assert!(daemon_parse(&format!("[{first},{{}}]"), &pool).is_err());
    }

    #[test]
    fn parallel_parse_matches_sequential_in_order() {
        for n in [0, 1, PARALLEL_MIN_MESSAGES - 1, PARALLEL_MIN_MESSAGES, 3001] {
            let parsed: Holder = serde_json::from_str(&doc(n)).unwrap();
            assert_eq!(ids(&parsed.messages), ids(&sequential(n)), "n={n}");
        }
    }

    #[test]
    fn reader_and_value_inputs_parse_identically() {
        let n = PARALLEL_MIN_MESSAGES + 7;
        let text = doc(n);
        let parsed: Holder = serde_json::from_reader(text.as_bytes()).unwrap();
        assert_eq!(ids(&parsed.messages), ids(&sequential(n)));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let parsed: Holder = serde_json::from_value(value).unwrap();
        assert_eq!(ids(&parsed.messages), ids(&sequential(n)));
    }

    #[test]
    #[ignore = "paired short-session parsing benchmark, run explicitly"]
    fn benchmark_short_session_topology_query() {
        use std::{hint::black_box, time::Instant};
        for count in [0, 1, 16] {
            let raws: Vec<Box<RawValue>> = (0..count)
                .map(|index| serde_json::from_str(&message_json(index)).unwrap())
                .collect();
            for pair in 0..5 {
                let legacy = || {
                    let start = Instant::now();
                    for _ in 0..500 {
                        black_box(
                            std::thread::available_parallelism()
                                .map(|n| n.get())
                                .unwrap_or(1)
                                .min(MAX_THREADS),
                        );
                        let parsed: Result<Vec<_>, _> =
                            raws.iter().map(|raw| parse_one(raw)).collect();
                        black_box(parsed.unwrap());
                    }
                    start.elapsed()
                };
                let optimized = || {
                    let start = Instant::now();
                    for _ in 0..500 {
                        black_box(
                            parse_raw_messages(black_box(&raws), None, &OnceCell::new()).unwrap(),
                        );
                    }
                    start.elapsed()
                };
                let (before, after) = if pair % 2 == 0 {
                    (legacy(), optimized())
                } else {
                    let after = optimized();
                    (legacy(), after)
                };
                eprintln!(
                    "short-session count={count} pair={pair}: before={before:?} after={after:?}"
                );
            }
        }
    }

    #[test]
    fn a_malformed_message_is_an_error_not_a_silent_drop() {
        let n = PARALLEL_MIN_MESSAGES + 1;
        let text = doc(n).replacen(r#""role":"user""#, r#""role":"nobody""#, 1);
        assert!(serde_json::from_str::<Holder>(&text).is_err());
    }
}
