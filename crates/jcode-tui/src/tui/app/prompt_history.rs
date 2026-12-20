//! Session-local prompt recall and the Ctrl+R reverse search overlay.
//!
//! Every submitted prompt is recorded to a session-specific JSONL journal
//! (JSONL, one JSON-encoded string per line, append-only with periodic
//! compaction). Recording dedupes: resubmitting an existing prompt moves it to
//! the most-recent slot instead of storing a second copy. Up/Down prompt
//! recall and Ctrl+R search the same journal, independent of the transcript.
//! Restoring a checkpoint never erases recall, and switching sessions never
//! exposes another session's prompts. The legacy global history is not loaded.

use super::{App, DisplayMessage};
use crossterm::event::{KeyCode, KeyModifiers};
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "prompt_history_cache_tests.rs"]
mod cache_tests;

/// Hard cap on persisted history entries (after dedupe, newest kept).
pub(crate) const MAX_PERSISTED_PROMPTS: usize = 1000;
/// Bound journal reads and retained recall while keeping full submitted prompts.
const MAX_PERSISTED_BYTES: usize = 32 * 1024 * 1024;
const MAX_CACHED_SESSIONS: usize = 8;
/// Cap on search matches kept in the overlay state.
const MAX_SEARCH_MATCHES: usize = 50;

/// State for the Ctrl+R reverse history search overlay.
#[derive(Debug, Clone, Default)]
pub(crate) struct PromptHistorySearchState {
    /// Current filter text typed into the overlay.
    pub(crate) query: String,
    /// Selected index into `matches` (0 = newest match).
    pub(crate) selected: usize,
    /// Matching prompts, newest first, refreshed on every query change.
    /// Empty until the user types a query (readline-style: no results are
    /// shown for an empty query).
    pub(crate) matches: Vec<String>,
    /// Input-line draft captured when the search opened, restored on cancel
    /// (Esc) or when the query stops matching anything.
    pub(crate) original_input: String,
    /// Cursor position matching `original_input`.
    pub(crate) original_cursor: usize,
}

/// Ownership is separate from the transcript because SessionId can arrive
/// before History replaces the previous session's displayed messages.
#[derive(Default)]
pub(super) struct PromptHistoryScope {
    session_id: Option<String>,
    display_session_id: Option<String>,
    display_is_backfill: bool,
    sessions: std::collections::HashMap<String, (Vec<String>, u64)>,
    loaded_revision: u64,
    switch_pending: bool,
    pub(super) switch_request: Option<u64>,
    switch_target: Option<String>,
    switch_had_history: bool,
    history_identity_after: Option<u64>,
    pending_submissions: Vec<String>,
    pending_peer_messages: Vec<(String, String)>,
    writer: PromptHistoryWriter,
    #[cfg(test)]
    pub(super) persistence_test_path: Option<PathBuf>,
    #[cfg(test)]
    pub(super) persistence_test_enabled: bool,
}

#[path = "prompt_history_writer.rs"]
mod writer;
use writer::{PromptHistoryWrite, PromptHistoryWriter};

pub(crate) fn history_file_path(session_id: &str) -> Option<PathBuf> {
    if crate::tui::is_ssh_remote() {
        // Keep recall in-memory for this attachment, not mixed with local hosts.
        return None;
    }
    crate::storage::jcode_dir()
        .ok()
        // Encode the id instead of trusting it as a path component.
        .map(|dir| {
            dir.join("prompt-history")
                .join(format!("{}.jsonl", hex::encode(session_id)))
        })
}

/// Load persisted prompts (oldest to newest), deduped and capped.
pub(crate) fn load_from_path(path: &Path) -> Vec<String> {
    let Ok(entries) = read_history(path) else {
        return Vec::new();
    };
    entries
}

fn read_history(path: &Path) -> std::io::Result<Vec<String>> {
    use std::io::{Read, Seek, SeekFrom};
    // A stopped Windows replacement may leave only the previous .bak journal.
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::File::open(path.with_extension("bak"))?
        }
        Err(error) => return Err(error),
    };
    let start = file
        .metadata()?
        .len()
        .saturating_sub(MAX_PERSISTED_BYTES as u64);
    let prefix = u64::from(start > 0);
    file.seek(SeekFrom::Start(start - prefix))?;
    let mut bytes = Vec::new();
    file.take(MAX_PERSISTED_BYTES as u64 + prefix)
        .read_to_end(&mut bytes)?;
    // Include the preceding byte so an aligned complete line is not discarded.
    let offset = if start > 0 {
        bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |index| index + 1)
    } else {
        0
    };
    let content = std::str::from_utf8(&bytes[offset..])
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let entries = content
        .lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .filter(|entry| !entry.trim().is_empty())
        .collect();
    let mut entries = dedupe_keep_last(entries);
    cap_history(&mut entries);
    Ok(entries)
}

fn lock_history(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Compaction replaces the journal inode, so lock a stable sibling instead.
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    file.lock()?;
    // Recover before create/append can hide a staged-away journal.
    if !path.try_exists()? {
        match std::fs::rename(path.with_extension("bak"), path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(file)
}

/// Append an explicit submission under the same lock as historical backfills.
#[cfg(test)]
pub(crate) fn append_to_path(path: &Path, text: &str) {
    drop(append_submission_locked(path, text));
}

fn append_submission_locked(path: &Path, text: &str) -> Option<std::fs::File> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let lock = match lock_history(path) {
        Ok(lock) => lock,
        Err(error) => {
            crate::logging::warn(&format!(
                "prompt history: cannot lock {}: {error}",
                path.display()
            ));
            return None;
        }
    };
    if let Err(error) = append_locked(path, std::iter::once(text)) {
        crate::logging::warn(&format!("prompt history: append failed: {error}"));
        return None;
    }
    Some(lock)
}

/// Preserve disk recency when a client's cached historical snapshot is stale.
#[cfg(test)]
pub(super) fn append_snapshot_to_path(path: &Path, entries: &[String]) -> Option<Vec<String>> {
    append_snapshot_locked(path, entries).map(|(_lock, entries)| entries)
}

fn append_snapshot_locked(path: &Path, entries: &[String]) -> Option<(std::fs::File, Vec<String>)> {
    let lock = match lock_history(path) {
        Ok(lock) => lock,
        Err(error) => {
            crate::logging::warn(&format!(
                "prompt history: cannot lock {}: {error}",
                path.display()
            ));
            return None;
        }
    };
    let latest = match read_history(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            crate::logging::warn(&format!(
                "prompt history: cannot read {}: {error}",
                path.display()
            ));
            return None;
        }
    };
    let merged = backfill_history(&latest, entries.to_vec());
    if merged != latest
        && let Err(error) = rewrite_history(path, &merged)
    {
        crate::logging::warn(&format!("prompt history: backfill failed: {error}"));
        return None;
    }
    let saved = match read_history(path) {
        Ok(history) => history,
        Err(error) => {
            crate::logging::warn(&format!(
                "prompt history: cannot read saved journal: {error}"
            ));
            return None;
        }
    };
    Some((lock, saved))
}

fn append_locked<'a>(
    path: &Path,
    entries: impl IntoIterator<Item = &'a str>,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for text in entries {
        let line = serde_json::to_string(text).map_err(std::io::Error::other)?;
        if line.len() >= MAX_PERSISTED_BYTES {
            crate::logging::warn("prompt history: skipping entry beyond journal byte limit");
            continue;
        }
        if maybe_compact(path)? {
            file = std::fs::OpenOptions::new().append(true).open(path)?;
        }
        writeln!(file, "{line}")?;
    }
    maybe_compact(path)?;
    Ok(())
}

fn maybe_compact(path: &Path) -> std::io::Result<bool> {
    if std::fs::metadata(path)?.len() <= MAX_PERSISTED_BYTES as u64 {
        return Ok(false);
    }
    let entries = read_history(path)?;
    let mut out = String::new();
    for entry in &entries {
        let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        out.push_str(&line);
        out.push('\n');
    }
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

fn rewrite_history(path: &Path, entries: &[String]) -> std::io::Result<()> {
    let mut lines = Vec::new();
    for entry in entries {
        let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        if line.len() >= MAX_PERSISTED_BYTES {
            crate::logging::warn("prompt history: skipping entry beyond journal byte limit");
            continue;
        }
        line.push('\n');
        lines.push(line);
    }
    cap_history(&mut lines);
    crate::storage::write_text_secret(path, &lines.concat()).map_err(std::io::Error::other)
}

fn cap_history(entries: &mut Vec<String>) {
    entries.retain(|entry| entry.len() <= MAX_PERSISTED_BYTES);
    let (mut bytes, mut keep) = (0, 0);
    for entry in entries.iter().rev().take(MAX_PERSISTED_PROMPTS) {
        if entry.len() > MAX_PERSISTED_BYTES - bytes {
            break;
        }
        bytes += entry.len();
        keep += 1;
    }
    entries.drain(..entries.len() - keep);
}

/// Dedupe keeping the last occurrence of each entry, preserving order.
fn dedupe_keep_last(entries: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut reversed: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries.into_iter().rev() {
        if !crate::provider_catalog::is_standalone_api_key(&entry) && seen.insert(entry.clone()) {
            reversed.push(entry);
        }
    }
    reversed.reverse();
    reversed
}

/// Seed a restored transcript without treating reconstructed historical text
/// as newly submitted. Known journal entries keep their submission recency;
/// unknown runs are placed beside their chronological transcript anchors.
fn backfill_history(history: &[String], transcript: Vec<String>) -> Vec<String> {
    let positions: std::collections::HashMap<&str, usize> = history
        .iter()
        .enumerate()
        .map(|(index, prompt)| (prompt.as_str(), index))
        .collect();
    let mut insertions = vec![Vec::new(); history.len() + 1];
    let mut pending = Vec::new();
    let mut previous = None;
    for prompt in dedupe_keep_last(transcript) {
        if let Some(&index) = positions.get(prompt.as_str()) {
            insertions[index].append(&mut pending);
            previous = Some(index);
        } else {
            pending.push(prompt);
        }
    }
    // A shortened rewind snapshot may have no known anchor at all. Its
    // unknown text predates, rather than supersedes, submitted journal entries.
    insertions[previous.map_or(0, |index| index + 1)].append(&mut pending);
    let mut merged = Vec::new();
    for (index, entries) in insertions.into_iter().enumerate() {
        merged.extend(entries);
        if let Some(prompt) = history.get(index) {
            merged.push(prompt.clone());
        }
    }
    cap_history(&mut merged);
    merged
}

/// Collapse a prompt to a single display line for the search overlay.
fn single_line_preview(text: &str) -> String {
    let mut line: String = text
        .split('\n')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ⏎ ");
    if line.chars().count() > 160 {
        line = line.chars().take(159).collect();
        line.push('…');
    }
    line
}

impl App {
    fn prompt_history_path(&self, _session_id: &str) -> Option<PathBuf> {
        #[cfg(test)]
        if !self.prompt_history_scope.persistence_test_enabled {
            return self.prompt_history_scope.persistence_test_path.clone();
        }
        #[cfg(test)]
        return history_file_path(_session_id);
        #[cfg(not(test))]
        history_file_path(_session_id)
    }

    fn prompt_history_session_id(&self) -> String {
        if self.is_remote {
            self.remote_session_id
                .as_ref()
                .or(self.resume_session_id.as_ref())
                .unwrap_or(&self.session.id)
                .clone()
        } else {
            self.session.id.clone()
        }
    }

    /// Bind recall before changing the remote session id. The displayed
    /// transcript remains owned by the previous session until replaced.
    pub(super) fn activate_prompt_history(&mut self, session_id: &str) {
        let path = self.prompt_history_path(session_id);
        self.prompt_history_scope.writer.bind(path.clone());
        let revision = self.prompt_history_scope.writer.revision();
        if self.prompt_history_scope.session_id.as_deref() == Some(session_id) {
            self.refresh_prompt_history(session_id);
            return;
        }
        // Take the requested journal before evicting cold sessions.
        let cached = self.prompt_history_scope.sessions.remove(session_id);
        if let Some(previous) = self.prompt_history_scope.session_id.take() {
            if let Some(history) = self.persisted_prompt_history.take() {
                self.cache_prompt_history(
                    previous,
                    history,
                    self.prompt_history_scope.loaded_revision,
                );
            }
            // A search preview or saved history draft must never cross sessions.
            self.cancel_prompt_history_search();
            self.history_draft = None;
        } else {
            // The first binding owns the initial transcript and any test fixture.
            self.prompt_history_scope.display_session_id = Some(session_id.to_string());
        }
        let (history, loaded_revision) = cached
            .or_else(|| {
                self.persisted_prompt_history
                    .take()
                    .map(|history| (history, self.prompt_history_scope.loaded_revision))
            })
            .unwrap_or_else(|| (Vec::new(), revision));
        // Another process can save prompts without advancing this writer's revision.
        let (history, loaded_revision) = if let Some(path) = &path {
            let (latest, covered) = self.prompt_history_scope.writer.load(path);
            (backfill_history(&latest, history), covered)
        } else {
            (history, loaded_revision)
        };
        self.persisted_prompt_history = Some(history);
        self.prompt_history_scope.session_id = Some(session_id.to_string());
        self.prompt_history_scope.loaded_revision = loaded_revision;
        self.refresh_prompt_history(session_id);
    }

    fn cache_prompt_history(&mut self, session_id: String, history: Vec<String>, revision: u64) {
        let bytes = |history: &Vec<String>| {
            history.capacity() * std::mem::size_of::<String>()
                + history.iter().map(String::capacity).sum::<usize>()
        };
        let retained = bytes(&history);
        if self.prompt_history_scope.sessions.len() >= MAX_CACHED_SESSIONS
            || self
                .prompt_history_scope
                .sessions
                .values()
                .map(|(history, _)| bytes(history))
                .sum::<usize>()
                > MAX_PERSISTED_BYTES.saturating_sub(retained)
        {
            self.prompt_history_scope.sessions.clear();
        }
        if retained <= MAX_PERSISTED_BYTES {
            self.prompt_history_scope
                .sessions
                .insert(session_id, (history, revision));
        }
    }

    /// Another window attached to this session started a turn. Show what it
    /// sent, and when it was an auto-poke, treat the nudge as already given so
    /// this window does not send a duplicate one for the same open work.
    pub(super) fn handle_peer_user_message(&mut self, session_id: Option<&str>, content: &str) {
        let text = content.trim();
        if text.is_empty() {
            return;
        }
        let Some(owner) = session_id.filter(|owner| {
            !owner.is_empty()
                && *owner != ".."
                && !owner.contains(['/', '\\'])
                && !owner.chars().any(char::is_control)
        }) else {
            // Legacy frames cannot prove ownership, even for later backfill.
            if session_id.is_none() {
                self.set_status_notice(
                    "Peer prompts need a newer server. Update Jcode on the server and reconnect.",
                );
            }
            return;
        };
        let visible = self.peer_prompt_owner_is_visible(owner);
        if !super::commands::is_poke_message(text) {
            if let Some(swarm) = super::remote_notifications::swarm_delivery_display_message(text) {
                if visible {
                    self.push_display_message(swarm);
                }
                return;
            }
            self.record_peer_prompt_history(owner, text);
            if visible {
                self.push_display_message(DisplayMessage::user(text.to_string()));
            } else if self.prompt_history_scope.switch_pending
                && self.remote_session_id.as_deref() == Some(owner)
                && self.prompt_history_scope.display_session_id.as_deref() == Some(owner)
                && owner.len().saturating_add(text.len()) <= MAX_PERSISTED_BYTES
            {
                // A failed switch keeps this source transcript; successful History replaces it.
                let pending = &mut self.prompt_history_scope.pending_peer_messages;
                pending.push((owner.to_string(), text.to_string()));
                while pending.len() > MAX_PERSISTED_PROMPTS
                    || pending
                        .iter()
                        .map(|(owner, text)| owner.len() + text.len())
                        .sum::<usize>()
                        > MAX_PERSISTED_BYTES
                {
                    drop(pending.remove(0));
                }
            }
            return;
        }
        if !visible {
            return;
        }
        self.start_poke_request();
        let notice = crate::todo::auto_poke_display_summary(text)
            .map(str::to_string)
            .unwrap_or_else(|| {
                let count = text
                    .strip_prefix("You have ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|n| n.parse::<usize>().ok());
                match count {
                    Some(count) => format!(
                        "👉 {} incomplete todo{}. We poked it for you. /poke off to stop.",
                        count,
                        if count == 1 { "" } else { "s" },
                    ),
                    None => text.to_string(),
                }
            });
        self.push_display_message(DisplayMessage::system(notice));
        // Drop an identical continuation this window queued but has not sent.
        let before = self.queued_messages.len();
        self.queued_messages.retain(|queued| queued.trim() != text);
        if self.queued_messages.len() != before && !self.has_queued_followups() {
            self.pending_queued_dispatch = false;
        }
        if let Some(fingerprint) = self.current_incomplete_poke_fingerprint()
            && crate::todo::unwrap_auto_poke_reminder(text).starts_with("You have ")
        {
            // A peer owns continuation for this unchanged state. Do not send
            // competing retries from every attached window.
            self.peer_poke_fingerprint = Some(fingerprint);
        }
    }

    fn peer_prompt_owner_is_visible(&self, owner: &str) -> bool {
        !self.prompt_history_scope.switch_pending
            && self.remote_session_id.as_deref() == Some(owner)
            && self.prompt_history_scope.display_session_id.as_deref() == Some(owner)
    }

    fn record_peer_prompt_history(&mut self, owner: &str, text: &str) {
        let Some(text) = self.recordable_prompt(text) else {
            return;
        };
        let already_most_recent = if self.prompt_history_scope.session_id.as_deref() == Some(owner)
        {
            if self.peer_prompt_owner_is_visible(owner) {
                self.capture_visible_prompt_history();
            }
            let Some(history) = self.persisted_prompt_history.as_mut() else {
                return;
            };
            let already_most_recent = history.last().is_some_and(|last| last == text);
            history.retain(|entry| entry != text);
            history.push(text.to_string());
            cap_history(history);
            already_most_recent
        } else {
            // Cold disk journals load through the writer, including queued jobs.
            // SSH attachments retain the existing bounded memory cache instead.
            match self.prompt_history_scope.sessions.remove(owner) {
                Some((mut history, revision)) => {
                    history.retain(|entry| entry != text);
                    history.push(text.to_string());
                    cap_history(&mut history);
                    self.cache_prompt_history(owner.to_string(), history, revision);
                }
                None if self.prompt_history_path(owner).is_none() => {
                    let mut history = vec![text.to_string()];
                    cap_history(&mut history);
                    self.cache_prompt_history(owner.to_string(), history, 0);
                }
                None => {}
            }
            false
        };
        if !already_most_recent && let Some(path) = self.prompt_history_path(owner) {
            self.prompt_history_scope
                .writer
                .enqueue(PromptHistoryWrite::Submission(path, text.to_string()));
        }
    }

    fn refresh_prompt_history(&mut self, session_id: &str) {
        if let Some(path) = self.prompt_history_path(session_id)
            && let Some((latest, covered)) = self.prompt_history_scope.writer.take_saved(&path)
            && let Some(retained) = self.persisted_prompt_history.take()
        {
            self.persisted_prompt_history = Some(backfill_history(&latest, retained));
            self.prompt_history_scope.loaded_revision = covered;
        }
    }

    fn ensure_persisted_prompt_history_loaded(&mut self) {
        let session_id = self.prompt_history_session_id();
        self.activate_prompt_history(&session_id);
    }

    /// The first server id names the provisional startup session. Subsequent
    /// ids are real switches, even when the old transcript is still on screen.
    pub(super) fn set_remote_prompt_history_session(&mut self, session_id: &str) {
        if !self.prompt_history_switch_accepts(session_id, None)
            || !self.observe_swarm_navigation_session(session_id)
        {
            return;
        }
        self.prompt_history_scope.pending_peer_messages.clear();
        self.capture_visible_prompt_history();
        let adopting_startup = self.remote_session_id.is_none() && self.resume_session_id.is_none();
        let startup_prompts = match (adopting_startup, &self.persisted_prompt_history) {
            (true, Some(history)) => history.clone(),
            _ => Vec::new(),
        };
        self.activate_prompt_history(session_id);
        self.remote_session_id = Some(session_id.to_string());
        self.prompt_history_scope.switch_pending = false;
        self.prompt_history_scope.switch_request = None;
        self.prompt_history_scope.switch_target = None;
        self.prompt_history_scope.switch_had_history = false;
        for prompt in std::mem::take(&mut self.prompt_history_scope.pending_submissions) {
            self.store_prompt_history(&prompt);
        }
        if adopting_startup {
            self.prompt_history_scope.display_session_id = Some(session_id.to_string());
            for prompt in startup_prompts {
                self.record_prompt_history(&prompt);
            }
        }
    }

    /// A requested switch has not received SessionId/History yet. Do not let
    /// Up or Ctrl+R reveal the source session during that gap.
    pub(super) fn suspend_prompt_history_for_switch(&mut self) {
        self.capture_visible_prompt_history();
        self.cancel_prompt_history_search();
        self.history_draft = None;
        self.prompt_history_scope.switch_pending = true;
    }

    pub(super) fn cancel_prompt_history_switch(&mut self) {
        self.cancel_pending_swarm_navigation();
        self.prompt_history_scope.switch_pending = false;
        self.prompt_history_scope.switch_request = None;
        self.prompt_history_scope.switch_target = None;
        self.prompt_history_scope.switch_had_history = false;
        for prompt in std::mem::take(&mut self.prompt_history_scope.pending_submissions) {
            self.store_prompt_history(&prompt);
        }
        for (owner, prompt) in std::mem::take(&mut self.prompt_history_scope.pending_peer_messages)
        {
            if self.peer_prompt_owner_is_visible(&owner) {
                self.push_display_message_with_prompt_import(DisplayMessage::user(prompt), false);
            }
        }
    }

    pub(super) fn fail_prompt_history_switch(&mut self, id: u64) -> bool {
        if self.prompt_history_scope.switch_request == Some(id) {
            let had_history = self.prompt_history_scope.switch_had_history;
            self.cancel_prompt_history_switch();
            return had_history;
        }
        false
    }

    pub(super) fn suspend_prompt_history_for_request(
        &mut self,
        id: u64,
        target: Option<&str>,
        had_history: bool,
    ) {
        self.suspend_prompt_history_for_switch();
        self.prompt_history_scope.switch_request = Some(id);
        self.prompt_history_scope.switch_target = target.map(str::to_owned);
        self.prompt_history_scope.switch_had_history = had_history;
        self.prompt_history_scope.history_identity_after = Some(id);
    }

    pub(super) fn prompt_history_switch_accepts(
        &self,
        session_id: &str,
        history_request: Option<u64>,
    ) -> bool {
        let scope = &self.prompt_history_scope;
        if history_request
            .is_some_and(|id| scope.history_identity_after.is_some_and(|after| id < after))
            && self
                .remote_session_id
                .as_deref()
                .is_some_and(|current| current != session_id)
        {
            return false;
        }
        if !scope.switch_pending
            || (scope.switch_request.is_none() && scope.switch_target.is_none())
        {
            return true;
        }
        if history_request.is_some()
            && self.remote_session_id.as_deref() == Some(session_id)
            && history_request != scope.switch_request
        {
            return false;
        }
        match scope.switch_target.as_deref() {
            // A different authoritative session still cancels obsolete navigation.
            Some(target) => {
                target == session_id || self.remote_session_id.as_deref() != Some(session_id)
            }
            None => self.remote_session_id.as_deref() != Some(session_id),
        }
    }

    pub(super) fn reset_prompt_history_connection(&mut self) {
        self.prompt_history_scope.pending_peer_messages.clear();
        self.prompt_history_scope.switch_request = None;
        self.prompt_history_scope.switch_target = None;
        self.prompt_history_scope.switch_had_history = false;
        self.prompt_history_scope.history_identity_after = None;
    }

    pub(super) fn queue_prompt_history_resume(&mut self, session_id: String) {
        self.prepare_swarm_navigation_resume(&session_id);
        self.suspend_prompt_history_for_switch();
        self.prompt_history_scope.switch_target = Some(session_id.clone());
        self.workspace_client.queue_resume_session(session_id);
    }

    pub(super) async fn resume_session(
        &mut self,
        remote: &mut crate::tui::backend::RemoteConnection,
        session_id: &str,
    ) -> anyhow::Result<()> {
        self.check_prompt_history_switch()?;
        self.prepare_swarm_navigation_resume(session_id);
        let had_history = remote.has_loaded_history();
        match remote.resume_session(session_id).await {
            Ok(id) => {
                self.suspend_prompt_history_for_request(id, Some(session_id), had_history);
                Ok(())
            }
            Err(error) => {
                self.cancel_prompt_history_switch();
                Err(error)
            }
        }
    }

    pub(super) fn wait_for_prompt_history_switch(&mut self) -> bool {
        if self.prompt_history_scope.switch_request.is_some()
            || self.ssh_sessions.is_switch_pending()
            || self.swarm_navigation_pending()
        {
            self.set_status_notice("Wait for the current session switch to finish");
            true
        } else {
            false
        }
    }

    pub(super) fn check_prompt_history_switch(&self) -> anyhow::Result<()> {
        if self.prompt_history_scope.switch_request.is_some()
            || self.ssh_sessions.is_switch_pending()
        {
            anyhow::bail!("Wait for the current session switch to finish");
        }
        Ok(())
    }

    pub(super) async fn clear_session(
        &mut self,
        remote: &mut crate::tui::backend::RemoteConnection,
    ) -> anyhow::Result<()> {
        if self.wait_for_prompt_history_switch() {
            return Ok(());
        }
        let had_history = remote.has_loaded_history();
        self.suspend_prompt_history_for_request(remote.clear().await?, None, had_history);
        self.clear_provider_messages();
        self.clear_display_messages();
        self.queued_messages.clear();
        self.queued_images.clear();
        self.queued_commands.clear();
        self.queued_command_attachments.clear();
        self.pasted_contents.clear();
        self.pending_images.clear();
        self.clear_inline_image_state();
        self.clear_streaming_render_state();
        self.reset_session_usage();
        // Full transcript discard: diagrams and side panel pages
        // are both orphaned (same rationale as
        // reset_current_session; side panel is #605).
        crate::tui::mermaid::clear_active_diagrams();
        self.swarm_plan_items.clear();
        self.swarm_plan_version = None;
        self.swarm_plan_swarm_id = None;
        super::commands_review::clear_side_panel_for_new_session(self);
        self.is_processing = false;
        self.status = super::ProcessingStatus::Idle;
        self.set_status_notice("Session cleared");
        Ok(())
    }

    /// Import restored/remote prompts once, without replaying older transcript
    /// entries over the journal's more recent (possibly rewound) submissions.
    pub(super) fn capture_visible_prompt_history(&mut self) {
        if self.prompt_history_scope.switch_pending {
            return;
        }
        self.ensure_persisted_prompt_history_loaded();
        if self.prompt_history_scope.display_session_id != self.prompt_history_scope.session_id {
            return;
        }
        if self.prompt_history_scope.display_is_backfill {
            self.backfill_visible_prompt_history(usize::MAX);
            return;
        }
        let prompts: Vec<String> = self
            .display_messages
            .iter()
            .filter(|message| message.role == "user")
            .map(|message| message.content.clone())
            .collect();
        let fresh_start = prompts
            .iter()
            .rposition(|prompt| {
                self.persisted_prompt_history
                    .as_ref()
                    .is_some_and(|history| history.iter().any(|entry| entry == prompt.trim()))
            })
            .map_or(0, |index| index + 1);
        if fresh_start > 0 {
            self.backfill_visible_prompt_history(fresh_start);
        }
        for prompt in prompts.into_iter().skip(fresh_start) {
            self.store_prompt_history(&prompt);
        }
    }

    /// Re-rendering retained messages (notably local checkpoint restore) is
    /// not a resubmission and must not move them ahead of removed prompts.
    pub(super) fn import_prompt_history(&mut self, text: &str) {
        if self.prompt_history_scope.switch_pending {
            return;
        }
        self.ensure_persisted_prompt_history_loaded();
        if !self
            .persisted_prompt_history
            .as_ref()
            .is_some_and(|history| history.iter().any(|entry| entry == text.trim()))
        {
            self.store_prompt_history(text);
        }
    }

    /// Called only after the old transcript has been cleared/replaced.
    pub(super) fn adopt_prompt_history_display(&mut self) {
        self.prompt_history_scope.pending_peer_messages.clear();
        self.ensure_persisted_prompt_history_loaded();
        self.prompt_history_scope.display_session_id = self.prompt_history_scope.session_id.clone();
        self.prompt_history_scope.display_is_backfill = true;
        self.backfill_visible_prompt_history(usize::MAX);
    }

    /// Replacement/restoration is historical seeding, unlike a live user row
    /// passed through push_display_message or an explicit submitted prompt.
    fn backfill_visible_prompt_history(&mut self, visible_user_rows: usize) {
        if self.prompt_history_scope.switch_pending
            || self.pending_login.is_some()
            || self.pending_account_input.is_some()
            || self.pending_ssh_remote_name.is_some()
            || self.prompt_history_scope.display_session_id != self.prompt_history_scope.session_id
        {
            return;
        }
        let transcript = self
            .display_messages
            .iter()
            .filter(|message| message.role == "user")
            .take(visible_user_rows)
            .map(|message| message.content.trim().to_string())
            .filter(|text| !text.is_empty() && !text.starts_with('/') && !text.starts_with('!'))
            .collect();
        let Some(history) = self.persisted_prompt_history.as_deref() else {
            return;
        };
        let merged = backfill_history(history, transcript);
        if merged == history {
            return;
        }
        if let Some(path) = self.prompt_history_path(&self.prompt_history_session_id()) {
            self.prompt_history_scope
                .writer
                .enqueue(PromptHistoryWrite::Backfill(path, merged.clone()));
        }
        self.persisted_prompt_history = Some(merged);
    }

    /// Recall is independent of transcript truncation and strictly session-local.
    pub(super) fn merged_prompt_history(&mut self) -> Vec<String> {
        if self.prompt_history_scope.switch_pending {
            return Vec::new();
        }
        self.capture_visible_prompt_history();
        self.persisted_prompt_history.clone().unwrap_or_default()
    }

    /// Record a submitted prompt into the persistent history. Only new
    /// content is stored: resubmitting an existing prompt moves it to the
    /// most-recent slot instead of adding a duplicate. No-op for empty
    /// prompts and while a login/account/ssh input interception is pending
    /// (those inputs can contain secrets).
    pub(super) fn record_prompt_history(&mut self, text: &str) {
        // Skill/slash expansion can update an existing user display message
        // after it was inserted. Seed that older text before this submission,
        // not later during rewind when it would incorrectly become newest.
        self.capture_visible_prompt_history();
        if self.prompt_history_scope.switch_request.is_some() {
            if let Some(text) = self.recordable_prompt(text) {
                let pending = &mut self.prompt_history_scope.pending_submissions;
                pending.push(text.to_string());
                if pending.len() > MAX_PERSISTED_PROMPTS {
                    pending.remove(0);
                }
            }
        } else {
            self.store_prompt_history(text);
        }
    }

    fn recordable_prompt<'a>(&self, text: &'a str) -> Option<&'a str> {
        if self.pending_login.is_some()
            || self.pending_account_input.is_some()
            || self.pending_ssh_remote_name.is_some()
        {
            return None;
        }
        let text = text.trim();
        // Slash commands and input-line shell commands are not conversational
        // prompts, and a pasted standalone API key must never be stored.
        (!text.is_empty()
            && !text.starts_with('/')
            && !text.starts_with('!')
            && !crate::provider_catalog::is_standalone_api_key(text))
        .then_some(text)
    }

    fn store_prompt_history(&mut self, text: &str) {
        let Some(trimmed) = self.recordable_prompt(text) else {
            return;
        };
        self.ensure_persisted_prompt_history_loaded();
        let Some(history) = self.persisted_prompt_history.as_mut() else {
            return;
        };
        let already_most_recent = history.last().is_some_and(|last| last == trimmed);
        history.retain(|prompt| prompt != trimmed);
        history.push(trimmed.to_string());
        cap_history(history);
        // Disk writes are skipped in unit tests (shared JCODE_HOME) and when
        // the prompt is already the newest entry (no state change to persist).
        if !already_most_recent
            && let Some(path) = self.prompt_history_path(&self.prompt_history_session_id())
        {
            self.prompt_history_scope
                .writer
                .enqueue(PromptHistoryWrite::Submission(path, trimmed.to_string()));
        }
    }

    /// Open the Ctrl+R reverse history search overlay. No matches are shown
    /// until the user types a query; the current input-line draft is saved so
    /// Esc can restore it after the live preview overwrites the input.
    pub(super) fn open_prompt_history_search(&mut self) {
        self.capture_visible_prompt_history();
        self.prompt_history_search = Some(PromptHistorySearchState {
            original_input: self.input.clone(),
            original_cursor: self.cursor_pos,
            ..PromptHistorySearchState::default()
        });
    }

    fn refresh_prompt_history_search_matches(&mut self) {
        let history = self.merged_prompt_history();
        let Some(state) = self.prompt_history_search.as_mut() else {
            return;
        };
        let query = state.query.trim().to_string();
        // Readline-style: an empty query matches nothing (the overlay only
        // shows results once the user starts typing).
        let mut matches: Vec<String> = if query.is_empty() {
            Vec::new()
        } else {
            let mut scored: Vec<(i32, usize, String)> = history
                .into_iter()
                .enumerate()
                .filter_map(|(recency, prompt)| {
                    // Free-form matcher: the query may match anywhere in the
                    // prompt (the slash-command scorer requires an anchored
                    // start and misses mid-prompt words).
                    jcode_fuzzy::fuzzy_score(&query, &prompt).map(|score| (score, recency, prompt))
                })
                .collect();
            // Best fuzzy score first; ties broken by recency (newest first).
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
            scored.into_iter().map(|(_, _, prompt)| prompt).collect()
        };
        matches.truncate(MAX_SEARCH_MATCHES);
        state.selected = state.selected.min(matches.len().saturating_sub(1));
        state.matches = matches;
        self.apply_prompt_history_search_preview();
    }

    /// Live-preview the selected match in the input line (readline-style).
    /// Falls back to the saved draft when nothing matches.
    fn apply_prompt_history_search_preview(&mut self) {
        let Some(state) = self.prompt_history_search.as_ref() else {
            return;
        };
        match state.matches.get(state.selected) {
            Some(prompt) => {
                self.input = prompt.clone();
                self.cursor_pos = self.input.len();
            }
            None => {
                self.input = state.original_input.clone();
                self.cursor_pos = state.original_cursor;
            }
        }
    }

    /// Close the search overlay and restore the input-line draft that was
    /// active when it opened.
    pub(super) fn cancel_prompt_history_search(&mut self) {
        if let Some(state) = self.prompt_history_search.take() {
            self.input = state.original_input;
            self.cursor_pos = state.original_cursor;
        }
    }

    /// Handle a key event while the history search overlay is open.
    /// Consumes every key until the overlay closes (Enter/Esc).
    pub(super) fn handle_prompt_history_search_key(
        &mut self,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) {
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        match code {
            KeyCode::Esc => {
                self.cancel_prompt_history_search();
            }
            KeyCode::Char('g') | KeyCode::Char('c') | KeyCode::Char('d') if ctrl => {
                self.cancel_prompt_history_search();
            }
            KeyCode::Enter => {
                let selected = self
                    .prompt_history_search
                    .as_ref()
                    .and_then(|state| state.matches.get(state.selected).cloned());
                self.prompt_history_search = None;
                if let Some(prompt) = selected {
                    self.input = prompt;
                    self.cursor_pos = self.input.len();
                    self.reset_tab_completion();
                    self.sync_model_picker_preview_from_input();
                }
            }
            // Up (or Ctrl+R again, readline-style) steps to an older match.
            KeyCode::Up => self.step_prompt_history_search(1),
            KeyCode::Char('r') if ctrl => self.step_prompt_history_search(1),
            KeyCode::Down => self.step_prompt_history_search(-1),
            KeyCode::Backspace => {
                if let Some(state) = self.prompt_history_search.as_mut() {
                    state.query.pop();
                }
                self.refresh_prompt_history_search_matches();
            }
            _ => {
                if let Some(text) = super::input::text_input_for_key(code, modifiers) {
                    if let Some(state) = self.prompt_history_search.as_mut() {
                        state.query.push_str(&text);
                        state.selected = 0;
                    }
                    self.refresh_prompt_history_search_matches();
                }
            }
        }
    }

    fn step_prompt_history_search(&mut self, delta: i64) {
        let Some(state) = self.prompt_history_search.as_mut() else {
            return;
        };
        if state.matches.is_empty() {
            return;
        }
        let max = state.matches.len() as i64 - 1;
        state.selected = (state.selected as i64 + delta).clamp(0, max) as usize;
        self.apply_prompt_history_search_preview();
    }

    /// Render-friendly snapshot of the search overlay for the UI layer.
    pub(crate) fn prompt_history_search_view(&self) -> Option<crate::tui::PromptHistorySearchView> {
        let state = self.prompt_history_search.as_ref()?;
        Some(crate::tui::PromptHistorySearchView {
            query: state.query.clone(),
            matches: state
                .matches
                .iter()
                .map(|prompt| single_line_preview(prompt))
                .collect(),
            selected: state.selected,
        })
    }
}

#[cfg(test)]
#[path = "prompt_history_saved_tests.rs"]
mod saved_tests;

#[cfg(test)]
#[path = "prompt_history_order_tests.rs"]
mod order_tests;
