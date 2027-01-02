//! Run at most two independent session uploads: normal work, plus one slot
//! reserved for a fresh save while a slow request is in flight. Never overlap
//! requests for the same session, or parallelize chunks within a session.
use super::*;
use futures::{StreamExt, stream::FuturesUnordered};
use std::collections::VecDeque;

pub(super) struct Target<'a> {
    pub client: &'a reqwest::Client,
    pub api_base: &'a str,
    pub api_key: &'a str,
    pub generation: u64,
    pub source: &'static str,
    pub host: Option<String>,
}

// Only retain a count and digest of acknowledged messages, never the payload.
// A retry must match both the original durable base and the actual wire prefix
// (including sequence numbers). A restart or changed account simply replays.
#[derive(Clone)]
pub(super) struct Accepted {
    base: SessionProgress,
    count: usize,
    hash: u64,
}

impl Accepted {
    fn hash(messages: &[WireMessage]) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        messages.hash(&mut hasher);
        hasher.finish()
    }

    fn offset(&self, progress: &SessionProgress, messages: &[WireMessage]) -> usize {
        if self.base == *progress
            && self.count <= messages.len()
            && Self::hash(&messages[..self.count]) == self.hash
        {
            self.count
        } else {
            0
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Publish {
    Transcript,
    Metadata,
    Notice,
}

struct Job {
    id: String,
    path: PathBuf,
    revision: [u64; 4],
    progress: SessionProgress,
    mode: Publish,
    cursor: Option<journal::Cursor>,
    accepted: Option<Accepted>,
}

/// One-shot sync result, never stored in bulk.
#[allow(clippy::large_enum_variant)]
enum Outcome {
    Uploaded {
        transcript: Option<SessionProgress>,
        cursor: Option<Box<journal::Cursor>>,
        sidecars: Option<todo_payload::Sidecars>,
    },
    CheckedNotice((usize, u64)),
    Skipped(Option<SessionProgress>),
    Failed(Option<Accepted>),
    LoadError,
    Disabled,
}

struct Finished {
    id: String,
    revision: [u64; 4],
    sent: usize,
    outcome: Outcome,
}

impl Job {
    // A queued cursor or streaming reader can follow a verified append.
    // Never pair the new count and fingerprint with the old file revision,
    // upgrade a metadata-only refresh to a transcript send, or race an ACK
    // from another daemon that has already covered part of our suffix.
    fn follow_append(&mut self, observed: [u64; 4], peer: Option<&SessionProgress>) -> bool {
        if self.mode == Publish::Notice {
            return false;
        }
        if peer.is_some_and(|p| p.wire_version == WIRE_VERSION && p.revision == Some(observed)) {
            self.mode = Publish::Metadata;
        } else if self.mode == Publish::Metadata || peer != Some(&self.progress) {
            return false;
        }
        self.revision = observed;
        true
    }

    async fn run(mut self, target: &Target<'_>) -> Finished {
        let mut timing = SyncTiming::new("upload");
        let mut sent = 0;
        let outcome = self.publish(target, &mut sent).await;
        timing.outcome = match outcome {
            Outcome::Uploaded { .. } => "success",
            Outcome::CheckedNotice(_) => "skipped_unchanged_notice",
            Outcome::Skipped(_) => "skipped_empty_or_debug",
            Outcome::Failed(_) => "error",
            Outcome::LoadError => "load_error",
            Outcome::Disabled => "skipped_disabled",
        };
        Finished {
            id: self.id,
            revision: self.revision,
            sent,
            outcome,
        }
    }

    async fn publish(&mut self, target: &Target<'_>, sent: &mut usize) -> Outcome {
        let mut next = SessionProgress {
            wire_version: WIRE_VERSION,
            revision: Some(self.revision),
            mtime_ms: self.revision[0].max(self.revision[2]) / 1_000_000,
            ..self.progress.clone()
        };
        let prepared = match journal::prepare(
            &self.path,
            &self.id,
            self.revision,
            &self.progress,
            self.cursor.take(),
        ) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => {
                return Outcome::Skipped((self.mode == Publish::Transcript).then_some(next));
            }
            Err(_) => return Outcome::LoadError,
        };
        if let Some(cursor) = &prepared.cursor
            && cursor.revision != self.revision
        {
            let state = load_state_snapshot();
            if !state.enabled || state.generation != target.generation {
                return Outcome::Disabled;
            }
            let peer = state.sessions.get(&self.id);
            if !self.follow_append(cursor.revision, peer) {
                // Reconcile against the new ACK, without consuming the
                // sidecar change or publishing unconfirmed progress.
                return Outcome::Skipped(None);
            }
            next.revision = Some(self.revision);
            next.mtime_ms = self.revision[0].max(self.revision[2]) / 1_000_000;
        }
        let journal::Prepared {
            session,
            mut messages,
            tail,
            loaded_snapshot,
            uploaded,
            fingerprint,
            cursor,
        } = prepared;
        next.uploaded = uploaded;
        next.fingerprint = Some(fingerprint);
        if self.mode != Publish::Transcript {
            // Keep canonical title and visibility checks, but never replay an
            // already ACKed transcript because another build hashed it differently.
            if session.id != self.id || session_revision(&self.path) != self.revision {
                return Outcome::Skipped(None);
            }
            messages = Vec::new();
            if self.mode == Publish::Notice {
                let Some(ack) = self.progress.turn_notice else {
                    return Outcome::Skipped(None);
                };
                if target.source != "local" || uploaded != self.progress.uploaded {
                    return Outcome::Skipped(None);
                }
                let Some(row) = tail.upgrade(&self.progress) else {
                    return Outcome::CheckedNotice(ack);
                };
                // Only the digest changes, even if an older client produced
                // a different fingerprint for the actual conversation.
                next = self.progress.clone();
                next.turn_notice = Some((row.seq, turn_notice::digest(&row)));
                messages.push(row);
            }
        } else if target.source == "local" && session.id == self.id {
            commits::observe(&session, uploaded, loaded_snapshot);
            next.turn_notice = tail.project(&mut messages, uploaded, &self.progress);
        }
        let todos = todo_payload::load(&session);
        let title = synced_session_title(&session, todos.title.as_deref())
            .map(bounded_metadata)
            .map(str::to_owned);
        let cwd = session
            .working_dir
            .as_deref()
            .map(bounded_metadata)
            .map(str::to_owned);
        let model = session
            .model
            .as_deref()
            .map(bounded_metadata)
            .map(str::to_owned);
        let mut body = UploadBody {
            title: title.as_deref(),
            source: target.source,
            host: target.host.clone(),
            cwd: cwd.as_deref(),
            model: model.as_deref(),
            created_at: session.created_at.to_rfc3339(),
            updated_at: session.updated_at.to_rfc3339(),
            transcript_bytes: match self.path.metadata() {
                Ok(meta) if meta.len() > 0 => Some(meta.len()),
                _ => None,
            },
            edit_stats: local_edit_stats(&self.path, &self.id),
            todos: Some(&todos),
            messages: &[],
        };
        // Blank sessions can have zero uploaded messages even after an ACK.
        // Only initial progress identifies the first upload, not the count.
        let first_local_phone_upload = session.created_from_phone
            && target.source == "local"
            && session.id == self.id
            && self.progress == SessionProgress::default();
        // Neither raw messages nor large replay/context vectors survive HTTP.
        drop(session);
        // A cold read of a large checkpoint can strand hundreds of MiB in
        // allocator arenas while the otherwise idle daemon waits for HTTP.
        // Skip the process-wide check on normal journal and sidecar updates.
        if loaded_snapshot && body.transcript_bytes.is_some_and(|n| n >= 8 * 1024 * 1024) {
            crate::process_memory::release_retained_heap_if_excessive(
                "mobile_sync_snapshot",
                crate::process_memory::retention_trim_threshold_bytes(),
                Duration::from_secs(10),
            );
        }
        let offset = self
            .accepted
            .as_ref()
            .map_or(0, |a| a.offset(&self.progress, &messages));
        let row_limit = if first_local_phone_upload {
            MAX_INITIAL_PHONE_MESSAGES_PER_UPLOAD
        } else {
            MAX_MESSAGES_PER_UPLOAD
        };
        let mut chunks = message_chunks(&messages[offset..], row_limit);
        // Preserve title, todos (including []), updated_at and other metadata
        // even when there are no new visible messages.
        if chunks.is_empty() {
            chunks.push(&[]);
        }
        for chunk in chunks {
            if self.mode == Publish::Notice {
                let state = load_state_snapshot();
                if !state.enabled || state.generation != target.generation {
                    return Outcome::Disabled;
                }
                if state.sessions.get(&self.id) != Some(&self.progress)
                    || session_revision(&self.path) != self.revision
                {
                    return Outcome::Skipped(None);
                }
            } else if !sync_still_enabled(target.generation) {
                return Outcome::Disabled;
            }
            body.messages = chunk;
            if upload(
                target.client,
                target.api_base,
                target.api_key,
                &self.id,
                &body,
            )
            .await
            .is_err()
            {
                let count = offset + *sent;
                return Outcome::Failed((count > 0).then(|| Accepted {
                    base: self.progress.clone(),
                    count,
                    hash: Accepted::hash(&messages[..count]),
                }));
            }
            *sent += chunk.len();
        }
        if first_local_phone_upload && sync_still_enabled(target.generation) {
            LOCAL_PHONE_SESSION_UPLOADED.notify_one();
        }
        Outcome::Uploaded {
            transcript: (self.mode != Publish::Metadata).then_some(next),
            cursor: cursor.map(Box::new),
            // A long chunked upload still only ACKs the snapshot it sent,
            // not a newer sidecar written while the requests were in flight.
            sidecars: todos.sidecars,
        }
    }
}

#[test]
fn appending_during_a_cold_scan_never_races_a_peer_ack_or_upgrades_a_sidecar() {
    let first = [1, 200, 0, 0];
    let last = [1, 200, 3, 100];
    let progress = SessionProgress {
        wire_version: WIRE_VERSION,
        revision: Some(first),
        uploaded: 100,
        ..Default::default()
    };
    let make = |mode| Job {
        id: "cold".into(),
        path: PathBuf::new(),
        revision: first,
        progress: progress.clone(),
        mode,
        cursor: None,
        accepted: None,
    };
    let mut job = make(Publish::Transcript);
    assert!(job.follow_append(last, Some(&progress)));
    assert_eq!(job.revision, last);
    assert_eq!(job.mode, Publish::Transcript);
    let mut refresh = make(Publish::Metadata);
    assert!(!refresh.follow_append(last, Some(&progress)));
    assert_eq!(refresh.mode, Publish::Metadata);
    let mut peer = progress.clone();
    peer.revision = Some([1, 200, 2, 50]);
    let mut raced = make(Publish::Transcript);
    assert!(!raced.follow_append(last, Some(&peer)));
    assert_eq!(raced.revision, first);
    assert!(!raced.follow_append(last, None));
    peer.revision = Some(last);
    assert!(raced.follow_append(last, Some(&peer)));
    assert_eq!(raced.mode, Publish::Metadata);
    assert_eq!(raced.revision, last);
    let mut repair = make(Publish::Notice);
    assert!(!repair.follow_append(last, Some(&peer)));
    assert_eq!(repair.revision, first);
}

// Do not consume or lose a notification for the in-flight session. Its later
// write must run only after its previous acknowledged high-water mark commits.
async fn priority_ready(running: &BTreeSet<String>, queued: bool) {
    while !queued
        && !DIRTY_SESSIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|id| !running.contains(id))
    {
        PRIORITY_WAKE.notified().await;
    }
    tokio::time::sleep(SYNC_DEBOUNCE).await;
}

pub(super) async fn run(
    target: Target<'_>,
    mut state: Arc<MobileSyncState>,
    memory: &mut SyncMemory,
    candidates: Vec<(String, PathBuf, u64)>,
    mut dirty: BTreeSet<String>,
) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let candidate_count = candidates.len();
    let mut unchanged_count = 0;
    let mut committed = 0;
    let mut updates = BTreeMap::new();
    let mut candidates = VecDeque::from(candidates);
    let mut running = BTreeSet::new();
    let mut requests = FuturesUnordered::new();
    let mut yielding = false;
    // A continuous stream of saves must not prevent pass completion or a
    // queued manual sync. Any unconsumed hint remains in the dirty set.
    let mut priority_budget = 16;
    let mut todo_budget = todo_payload::WATCH_LIMIT;
    // At most one extra cold read per tick, independent of how many peers
    // already ACKed failures. Never re-scan a backlog of dormant sessions.
    let mut notice_budget = turn_notice::WATCH_LIMIT;
    let mut notice_scheduled = false;
    loop {
        let (id, path, fresh) = if requests.is_empty() {
            if yielding {
                break;
            }
            let Some((id, path, _)) = candidates.pop_front() else {
                break;
            };
            let fresh = dirty.remove(&id);
            (id, path, fresh)
        } else {
            tokio::select! {
                biased;
                Some(Finished {id, revision, sent, outcome}) = requests.next() => {
                    running.remove(&id);
                    report.messages_uploaded += sent;
                    match outcome {
                        Outcome::Uploaded { transcript, cursor, sidecars } => {
                            memory.failures.remove(&id);
                            if let Some(sent) = sidecars {
                                memory.todos.remember(&id, sent);
                            }
                            memory.journals.remember(&id, cursor.map(|cursor| *cursor));
                            if let Some(progress) = transcript {
                                if let Some(ack) = progress.turn_notice {
                                    memory.notices.remember(&id, ack);
                                }
                                updates.insert(id, progress);
                            }
                            report.sessions_uploaded += 1;
                        }
                        Outcome::CheckedNotice(ack) => {
                            memory.failures.remove(&id);
                            memory.notices.remember(&id, ack);
                        }
                        Outcome::Skipped(progress) => {
                            memory.failures.remove(&id);
                            if let Some(progress) = progress {
                                updates.insert(id, progress);
                            }
                        }
                        Outcome::Failed(accepted) => {
                            report.errors += 1;
                            memory.failed(&id, revision, Instant::now()).accepted = accepted;
                        }
                        Outcome::LoadError => { memory.failed(&id, revision, Instant::now()); }
                        Outcome::Disabled => { mark_dirty(&id); yielding = true; priority_budget = 0; }
                    }
                    // Publish completed progress before waiting for a different
                    // session. A stalled request must not hold up an ack.
                    if !requests.is_empty() && !updates.is_empty() {
                        commit_progress(target.generation, &updates)?;
                        committed += updates.len();
                        updates.clear();
                    }
                    yielding |= !DIRTY_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
                    continue;
                }
                _ = priority_ready(&running, !dirty.is_empty()), if requests.len() == 1 && priority_budget > 0 => {
                    priority_budget -= 1;
                    // Never adopt a new account's save into an in-flight pass
                    // using the previous account's credentials.
                    if storage::jcode_dir()? != memory.scope.0
                        || subscription_api::configured_api_base() != target.api_base
                        || crate::subscription_catalog::configured_api_key().as_deref() != Some(target.api_key)
                    {
                        yielding = true;
                        priority_budget = 0;
                        continue;
                    }
                    let priority = {
                        let mut pending = DIRTY_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
                        let id = pending.iter().find(|id| !running.contains(*id)).cloned();
                        id.and_then(|id| pending.take(&id))
                    };
                    if let Some(id) = priority {
                        dirty.remove(&id);
                        candidates.retain(|(candidate, _, _)| candidate != &id);
                        yielding = true;
                        let path = crate::session::session_path(&id)?;
                        (id, path, true)
                    } else {
                        // Initial dirty candidates are sorted ahead of backlog.
                        let Some((id, path, _)) = candidates.pop_front() else { continue };
                        let fresh = dirty.remove(&id);
                        (id, path, fresh)
                    }
                }
            }
        };
        if !valid_session_id(&id) {
            continue;
        }
        let revision = session_revision(&path);
        // Candidates are newest first. Watch only a bounded active set, not
        // every historical session in the reconciliation inventory.
        let refresh = !fresh && todo_budget > 0 && {
            todo_budget -= 1;
            memory
                .todos
                .changed(&memory.scope.0, &id, memory.failures.contains_key(&id))
        };
        let matches =
            |p: &SessionProgress| p.wire_version == WIRE_VERSION && p.revision == Some(revision);
        // A fresh save resets failure backoff. Keep the verified prefix first
        // so an append can reuse it, but a rewritten prefix will still fail its hash.
        let accepted = memory.failures.get(&id).and_then(|f| f.accepted.clone());
        if memory.deferred(&id, revision, fresh, Instant::now()) {
            unchanged_count += 1;
            continue;
        }
        let unchanged = |state: &MobileSyncState| {
            !fresh
                && state
                    .sessions
                    .get(&id)
                    .is_some_and(|p| matches(p) && (!refresh || p.uploaded == 0))
        };
        let check_notice = unchanged(&state);
        if check_notice {
            let p = &state.sessions[&id];
            if notice_scheduled
                || notice_budget == 0
                || target.source != "local"
                || p.turn_notice.is_none()
            {
                unchanged_count += 1;
                continue;
            }
            notice_budget -= 1;
            if !memory.notices.pending(&id, p) {
                unchanged_count += 1;
                continue;
            }
        }
        state = load_state_snapshot();
        if !state.enabled || state.generation != target.generation {
            if fresh {
                mark_dirty(&id);
            }
            yielding = true;
            priority_budget = 0;
            continue;
        }
        if !check_notice && unchanged(&state) {
            unchanged_count += 1;
            continue;
        }
        let progress = updates
            .get(&id)
            .or_else(|| state.sessions.get(&id))
            .map_or_else(SessionProgress::default, Clone::clone);
        let mode = if check_notice {
            // A peer can update the state during the inventory scan. Never
            // turn a notice check into a transcript upload.
            if !matches(&progress) || !memory.notices.pending(&id, &progress) {
                unchanged_count += 1;
                continue;
            }
            notice_scheduled = true;
            Publish::Notice
        } else if fresh || !matches(&progress) {
            Publish::Transcript
        } else {
            Publish::Metadata
        };
        // The periodic owner may be a different process from the writer.
        // Let the cursor validate the durable ACK, even without a local hint.
        let cursor = memory.journals.take(&id);
        running.insert(id.clone());
        requests.push(
            Job {
                id,
                path,
                revision,
                progress,
                mode,
                cursor,
                accepted: if mode == Publish::Notice {
                    None
                } else {
                    accepted
                },
            }
            .run(&target),
        );
    }
    // Preserve consumed hints and the wakeup permit, including same-ID saves.
    for id in dirty {
        mark_dirty(&id);
    }
    if !DIRTY_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
    {
        PERSISTED.notify_one();
    }
    let mut commit = SyncTiming::new("progress_commit");
    commit.outcome = "error";
    commit_progress(target.generation, &updates)?;
    commit.outcome = if updates.is_empty() {
        "skipped_unchanged"
    } else {
        "success"
    };
    crate::logging::info(&format!(
        "mobile_sync candidates={candidate_count} unchanged={unchanged_count} progress_updates={}",
        committed + updates.len()
    ));
    Ok(report)
}
