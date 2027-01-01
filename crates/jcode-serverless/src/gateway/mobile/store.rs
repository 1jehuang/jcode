//! Cloud preferences are separate from the gateway's durable turn protocol.
//! Only completed, tenant-local execution transcripts can be imported.

use super::{TurnCancellations, check_dir, check_provider, history::visible_prompt, turn_context};
use crate::gateway::{
    handoff,
    turns::{StoredTranscript, StoredTurn},
    valid_session_id,
};
use crate::{TenantContext, TenantStore};
use anyhow::{Context, Result, anyhow, ensure};
use jcode_harness_api::SessionInfo;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SETTINGS: u64 = 16 * 1024;
// A transcript can contain both native and relay copies of a large attachment.
const MAX_TRANSCRIPT: u64 = 96 * 1024 * 1024;
const MAX_LIST_BYTES: u64 = 128 * 1024 * 1024;
const MAX_LIST: usize = 100;
const UNAVAILABLE: &str = "Cloud session storage unavailable";
const INVALID: &str = "Invalid Cloud session record";
const BUSY: &str = "Cloud session has an active or pending turn";

fn valid(id: &str) -> bool {
    id.strip_prefix("session_exec-")
        .is_some_and(|s| !s.is_empty())
        && valid_session_id(id)
}

fn milliseconds(time: SystemTime) -> i64 {
    // Session IDs and picker timestamps use unsigned time since the epoch.
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn open(store: &TenantStore, path: &str) -> Result<Option<File>> {
    match store.scoped_reader(path) {
        Ok(file) => Ok(Some(file)),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(_) => Err(anyhow!(UNAVAILABLE)),
    }
}

fn decode<T: DeserializeOwned>(file: File, limit: u64) -> Result<T> {
    ensure!(
        file.metadata().map_err(|_| anyhow!(UNAVAILABLE))?.len() <= limit,
        "Cloud session record too large"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!(UNAVAILABLE))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Cloud session record too large"
    );
    serde_json::from_slice(&bytes).map_err(|_| anyhow!(INVALID))
}

fn replace(store: &TenantStore, path: &str, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| anyhow!(INVALID))?;
    store
        .replace_scoped(path, &bytes)
        .map_err(|_| anyhow!(UNAVAILABLE))
}

fn transcript_file(store: &TenantStore, id: &str) -> Result<Option<File>> {
    ensure!(valid(id), "Invalid Cloud session ID");
    open(store, &format!("sessions/{id}.json"))
}

pub(super) fn transcript(ctx: &TenantContext, id: &str) -> Result<StoredTranscript> {
    match transcript_file(ctx.store(), id)? {
        Some(file) => decode(file, MAX_TRANSCRIPT),
        None => Ok(StoredTranscript::default()),
    }
}

// Never import a checkpoint prompt, worker binding, system override or route.
#[derive(Deserialize)]
struct Checkpoint {
    tenant_id: String,
    session_id: String,
    provider: String,
    #[serde(alias = "in_flight")]
    unfinished: bool,
    pending_turn_id: Option<String>,
    pending_dispatch: Option<serde::de::IgnoredAny>,
    turn_clock: Option<(String, u64)>,
}

fn checkpoint(store: &TenantStore, id: &str) -> Result<Option<Checkpoint>> {
    let Some(file) = open(store, &format!("sessions/{id}.checkpoint.json"))? else {
        return Ok(None);
    };
    let cp: Checkpoint = decode(file, MAX_TRANSCRIPT)?;
    ensure!(
        cp.tenant_id == store.tenant_id().as_key() && cp.session_id == id,
        INVALID
    );
    Ok(Some(cp))
}

/// The registry is process local. During a roll a different process can still
/// own the turn. A checkpoint on its own may be abandoned, and a lock alone
/// could be a metadata write. Only use their intersection for display. The
/// owner must independently validate the exact live turn for every operation.
pub(super) fn active_clock(
    store: &TenantStore,
    active: &TurnCancellations,
    id: &str,
) -> Result<Option<(String, Option<u64>)>> {
    if let Some(clock) = active.active_turn_clock(store.tenant_id().as_key(), id) {
        return Ok(Some(clock));
    }
    remote_clock(store, id)
}

pub(in crate::gateway) fn remote_clock(
    store: &TenantStore,
    id: &str,
) -> Result<Option<(String, Option<u64>)>> {
    use crate::gateway::continuity::{lease_held, uuid};
    ensure!(valid(id), INVALID);
    let Some(lock) = open(store, &format!("handoffs/{id}.lock"))? else {
        return Ok(None);
    };
    // Do not load a (potentially large) checkpoint for every idle chat.
    if !lease_held(&lock)? {
        return Ok(None);
    }
    let Some(cp) = checkpoint(store, id)? else {
        return Ok(None);
    };
    let Some(turn) = cp.pending_turn_id.filter(|turn| uuid(turn)) else {
        return Ok(None);
    };
    if !cp.unfinished
        || cp.pending_dispatch.is_some()
        || check_provider(&cp.provider).is_err()
        || open(store, &format!("handoffs/{id}.json"))?.is_some()
        || !lease_held(&lock)?
    {
        return Ok(None);
    }
    let start = cp
        .turn_clock
        .and_then(|(token, ms)| (token == turn && ms > 0).then_some(ms));
    Ok(Some((turn, start)))
}

#[derive(Serialize, Deserialize)]
pub(super) struct Settings {
    pub provider: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub working_dir: Option<String>,
    pub title: Option<String>,
}

pub(super) struct SettingsLock(File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        // As with the turn lease, a concurrent fork can retain the open file
        // description until exec. Release the lock before closing our copy.
        if self.0.unlock().is_err() {
            crate::gateway::oplog::log("Cloud settings unlock failed");
        }
    }
}

impl Settings {
    pub fn new(provider: &str, working_dir: Option<String>) -> Self {
        Self {
            provider: provider.into(),
            model: None,
            reasoning_effort: None,
            working_dir,
            title: None,
        }
    }

    fn saved(store: &TenantStore, id: &str) -> Result<Option<Self>> {
        ensure!(valid(id), "Invalid Cloud session ID");
        let Some(file) = open(store, &format!("mobile/{id}.json"))? else {
            return Ok(None);
        };
        let settings: Self = decode(file, MAX_SETTINGS)?;
        check_provider(&settings.provider)?;
        check_dir(settings.working_dir.as_deref())?;
        Ok(Some(settings))
    }

    pub fn load(ctx: &TenantContext, id: &str, provider: &str) -> Result<Self> {
        if let Some(settings) = Self::saved(ctx.store(), id)? {
            return Ok(settings);
        }
        // A guessed ID or a checkpoint alone is not an existing Cloud session.
        ensure!(
            summary(ctx.store(), id, MAX_TRANSCRIPT)?.bytes != 0,
            super::UnknownSession
        );
        let previous = checkpoint(ctx.store(), id)?.map(|cp| cp.provider);
        let provider = previous
            .as_deref()
            .filter(|p| check_provider(p).is_ok())
            .unwrap_or(provider);
        Ok(Self::new(provider, None))
    }

    // Bind a legacy transcript once, so later grants cannot silently change
    // its provider. Common reattachments are read-only.
    pub fn attach(ctx: &TenantContext, id: &str, provider: &str) -> Result<Self> {
        if let Some(settings) = Self::saved(ctx.store(), id)? {
            return Ok(settings);
        }
        let _lock = Self::lock(ctx)?;
        let settings = Self::load(ctx, id, provider)?;
        settings.save(ctx, id)?;
        Ok(settings)
    }

    // Serialize preference read/modify/write across overlapping gateway processes.
    pub fn lock(ctx: &TenantContext) -> Result<SettingsLock> {
        let lock = ctx
            .store()
            .scoped_lock_file("mobile/settings.lock")
            .map_err(|_| anyhow!(UNAVAILABLE))?;
        lock.lock().map_err(|_| anyhow!(UNAVAILABLE))?;
        Ok(SettingsLock(lock))
    }

    pub fn save(&self, ctx: &TenantContext, id: &str) -> Result<()> {
        ensure!(valid(id), "Invalid Cloud session ID");
        replace(ctx.store(), &format!("mobile/{id}.json"), self)
    }

    pub fn create(&self, ctx: &TenantContext, parent: Option<&str>) -> Result<SessionInfo> {
        let id = format!(
            "session_exec-chat-v1_{:013}_{}",
            milliseconds(SystemTime::now()),
            uuid::Uuid::new_v4().simple()
        );
        let mut copy = StoredTranscript::default();
        if let Some(parent) = parent {
            let original = transcript(ctx, parent)?;
            copy.turns = original.turns;
            // Keep only the messages. In particular the new session cannot
            // answer result lookups for the original turn or renew its tools.
            if let Some(history) = original
                .context
                .map(|c| c.history)
                .filter(|h| !h.is_empty())
                .or(original.relay_history)
            {
                let mut fresh = turn_context();
                fresh.history = history;
                copy.context = Some(fresh);
            }
        }
        self.save(ctx, &id)?;
        if !copy.turns.is_empty() {
            replace(ctx.store(), &format!("sessions/{id}.json"), &copy)?;
        }
        self.info(ctx, &id, false)
    }

    pub fn info(&self, ctx: &TenantContext, id: &str, running: bool) -> Result<SessionInfo> {
        Ok(summary(ctx.store(), id, MAX_TRANSCRIPT)?.info(id, Some(self), running))
    }

    pub fn clear(&self, ctx: &TenantContext, id: &str, active: &TurnCancellations) -> Result<()> {
        // Turn execution takes this same lease before loading history. The
        // registry alone cannot rule out an owner in a draining generation.
        let _lease = handoff::Lease::acquire(ctx, id)
            .map_err(|_| anyhow!(UNAVAILABLE))?
            .context(BUSY)?;
        ensure!(
            active
                .active_turn_id(ctx.tenant_id().as_key(), id)
                .is_none(),
            BUSY
        );
        let store = ctx.store();
        ensure!(open(store, &format!("handoffs/{id}.json"))?.is_none(), BUSY);
        let cp = checkpoint(store, id)?;
        ensure!(!cp.as_ref().is_some_and(|cp| cp.unfinished), BUSY);
        let saved = transcript_file(store, id)?.is_some();
        super::super::environments::clear_mobile(ctx, id).map_err(|_| anyhow!(UNAVAILABLE))?;
        super::super::session_cost::clear(ctx, id).map_err(|_| anyhow!(UNAVAILABLE))?;
        // Retain routing and the directory even for a pre-mobile conversation.
        self.save(ctx, id)?;
        if cp.is_some() {
            store
                .remove_scoped(format!("sessions/{id}.checkpoint.json"))
                .map_err(|_| anyhow!(UNAVAILABLE))?;
        }
        if saved {
            store
                .remove_scoped(format!("sessions/{id}.json"))
                .map_err(|_| anyhow!(UNAVAILABLE))?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Summary {
    title: Option<String>,
    bytes: u64,
    updated: Option<i64>,
}

// Session pickers do not materialize the (usually much larger) tool history,
// provider state or embedded images, and never parse a checkpoint body.
fn summary(store: &TenantStore, id: &str, limit: u64) -> Result<Summary> {
    #[derive(Deserialize)]
    struct Native {
        #[serde(default)]
        history: Vec<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct Preview {
        turns: Vec<StoredTurn>,
        context: Option<Native>,
    }
    let Some(file) = transcript_file(store, id)? else {
        return Ok(Summary::default());
    };
    let meta = file.metadata().map_err(|_| anyhow!(UNAVAILABLE))?;
    let preview: Preview = decode(file, limit)?;
    if preview.turns.is_empty()
        || (preview
            .turns
            .iter()
            .all(|t| t.prompt.trim().is_empty() && t.response.trim().is_empty())
            && preview.context.is_none_or(|c| c.history.is_empty()))
    {
        return Ok(Summary::default());
    }
    let title = preview
        .turns
        .iter()
        .filter_map(|turn| visible_prompt(&turn.prompt))
        .find_map(|text| text.trim().lines().next())
        .map(|text| {
            jcode_provider_metadata::redact_key_tokens(text)
                .chars()
                .take(120)
                .collect()
        });
    Ok(Summary {
        title,
        bytes: meta.len(),
        // Modification time is optional display metadata on some filesystems.
        updated: match meta.modified() {
            Ok(time) => Some(milliseconds(time)),
            Err(_) => None,
        },
    })
}

impl Summary {
    fn info(self, id: &str, settings: Option<&Settings>, running: bool) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            title: settings.and_then(|s| s.title.clone()).or(self.title),
            working_dir: settings.and_then(|s| s.working_dir.clone()),
            status: if running { "running" } else { "idle" }.into(),
            updated_at_ms: self.updated,
            transcript_bytes: Some(self.bytes),
            last_active_at_ms: running.then(|| milliseconds(SystemTime::now())),
            user_connected: false,
            edit_stats: None,
            parent_session_id: None,
            agent_label: None,
            swarm_status: None,
            saved: false,
            save_label: None,
            archived: false,
            archived_at_ms: None,
        }
    }
}

#[cfg(unix)]
fn candidates(store: &TenantStore, active: &TurnCancellations) -> Result<Vec<(i64, String, u64)>> {
    let dir = match store.open_sessions_dir() {
        Ok(dir) => dir,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(anyhow!(UNAVAILABLE)),
    };
    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let iter = rustix::fs::Dir::read_from(&dir).map_err(|_| anyhow!(UNAVAILABLE))?;
    for entry in iter.take(4096).flatten() {
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        let Some(id) = name
            .strip_suffix(".checkpoint.json")
            .or_else(|| name.strip_suffix(".json"))
            .filter(|id| valid(id))
        else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        match transcript_file(store, id) {
            Ok(Some(file)) => {
                let Ok(meta) = file.metadata() else { continue };
                entries.push((
                    meta.modified().map_or(0, milliseconds),
                    id.to_owned(),
                    meta.len(),
                ));
            }
            // First-turn sessions have no transcript until completion. The
            // checkpoint name alone never makes an abandoned attempt visible.
            Ok(None) if matches!(active_clock(store, active, id), Ok(Some(_))) => {
                entries.push((milliseconds(SystemTime::now()), id.to_owned(), 0));
            }
            _ => {}
        }
    }
    entries.sort_unstable_by(|a, b| b.cmp(a));
    Ok(entries)
}

#[cfg(not(unix))]
fn candidates(_: &TenantStore, _: &TurnCancellations) -> Result<Vec<(i64, String, u64)>> {
    anyhow::bail!(UNAVAILABLE)
}

pub(super) fn list(
    ctx: &TenantContext,
    active: &TurnCancellations,
    limit: Option<u32>,
) -> Result<Vec<SessionInfo>> {
    let limit = (limit.unwrap_or(MAX_LIST as u32) as usize).min(MAX_LIST);
    let store = ctx.store();
    let mut rows = Vec::new();
    if limit == 0 {
        return Ok(rows);
    }
    let mut budget = MAX_LIST_BYTES;
    for (_, id, len) in candidates(store, active)?.into_iter().take(256) {
        if rows.len() == limit {
            break;
        }
        if len > budget || len > MAX_TRANSCRIPT {
            continue;
        }
        budget -= len;
        let Ok(summary) = summary(store, &id, len) else {
            continue;
        };
        let Ok(settings) = Settings::saved(store, &id) else {
            continue;
        };
        let Ok(clock) = active_clock(store, active, &id) else {
            continue;
        };
        let running = clock.is_some();
        if summary.bytes != 0 || (running && settings.is_some()) {
            rows.push(summary.info(&id, settings.as_ref(), running));
        }
    }
    Ok(rows)
}

#[cfg(unix)]
#[test]
fn settings_unlock_before_an_inherited_descriptor_closes() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let lock = SettingsLock(file.reopen()?);
    lock.0.try_lock()?;
    let _inherited = lock.0.try_clone()?;
    drop(lock);
    file.reopen()?.try_lock()?;
    Ok(())
}
