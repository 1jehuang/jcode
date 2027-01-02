//! Per-tenant onboarding ledger: what happened between a user's first login and
//! their first completed turn.
//!
//! The ground truth for "has this tenant ever completed a turn" is the durable
//! transcript store: `sessions/<id>.json` is written only after a successful
//! turn (see `turns::store_result`), while `*.checkpoint.json` is written at
//! every submission. That invariant holds for every gateway generation, so a
//! session is classified as onboarding exactly when the tenant had no
//! transcript at the session's first submission. Sessions that predate this
//! ledger are classified only when the disk proves it (the tenant still has no
//! transcript, or it only ever had one session). Everything else is unknown,
//! never guessed.
//!
//! Admin-only diagnostics. Writes are best effort and never fail a turn.
use super::*;
use crate::TenantStore;
use std::collections::BTreeMap;
use std::path::Path;

const LEDGER: &str = "onboarding.json";
const LOCK: &str = "onboarding.lock";
const MAX_EVENTS: usize = 80;
const MAX_SESSIONS: usize = 256;
const MAX_LEDGER_BYTES: u64 = 512 * 1024;
const MAX_CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RECONSTRUCTED: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OnboardingEvent {
    pub at_unix_s: u64,
    /// `grant`, `vault_import_failed`, `submitted`, `completed`, `failed`,
    /// `rejected`, or `no_reply` (reconstructed: submitted, never finished).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TenantOnboardingSnapshot {
    pub tenant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<ExperienceFeedback>,
    /// `not_started` (no submission yet), `stuck` (submitted, never completed
    /// a turn), or `completed`.
    pub state: String,
    /// When live tracking began. None when only reconstructed from disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_since_unix_s: Option<u64>,
    /// Exact first completed turn, when observed by a tracking gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_completed_turn_unix_s: Option<u64>,
    /// Sessions proven to be onboarding sessions.
    pub onboarding_sessions: Vec<String>,
    /// Sessions proven not to be onboarding sessions.
    #[serde(default)]
    pub regular_sessions: Vec<String>,
    pub completed_sessions: usize,
    pub submitted_sessions: usize,
    /// True when `events` was rebuilt from checkpoints instead of recorded live.
    #[serde(default)]
    pub reconstructed: bool,
    pub events: Vec<OnboardingEvent>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Ledger {
    #[serde(default)]
    survey_sessions: Vec<String>,
    #[serde(default)]
    feedback_invited: Vec<String>,
    #[serde(default)]
    feedback: Option<ExperienceFeedback>,
    tracked_since_unix_s: u64,
    #[serde(default)]
    first_completed_turn_unix_s: Option<u64>,
    /// A completion happened that this ledger did not observe as the first.
    #[serde(default)]
    completion_untracked: bool,
    /// Session id -> onboarding verdict fixed at its first submission.
    #[serde(default)]
    sessions: BTreeMap<String, bool>,
    #[serde(default)]
    events: Vec<OnboardingEvent>,
}

#[derive(Default)]
struct SessionFiles {
    transcripts: Vec<String>,
    checkpoints: Vec<String>,
}

impl SessionFiles {
    fn observe(&mut self, name: &str) {
        if let Some(id) = name.strip_suffix(".checkpoint.json") {
            self.checkpoints.push(id.to_owned());
        } else if let Some(id) = name.strip_suffix(".json") {
            self.transcripts.push(id.to_owned());
        }
    }

    fn sorted_by_id(mut self) -> Self {
        self.checkpoints.sort_unstable();
        self.transcripts.sort_unstable();
        self
    }
}

fn session_files(tenant_dir: &Path) -> SessionFiles {
    let mut out = SessionFiles::default();
    let Ok(dir) = std::fs::read_dir(tenant_dir.join("sessions")) else {
        return out;
    };
    for entry in dir.take(10_000).flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        out.observe(name);
    }
    out.sorted_by_id()
}

/// Hide credential-looking tokens users paste while confused during setup.
pub(super) fn redact(text: &str) -> String {
    const PREFIXES: [&str; 6] = ["jck_", "sk-", "sess-", "AIza", "ghp_", "xox"];
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let trimmed = word.trim_start_matches(|c: char| !c.is_alphanumeric());
        if word.len() >= 16 && PREFIXES.iter().any(|p| trimmed.starts_with(p)) {
            let keep = word.len() - trimmed.len() + trimmed.find(['_', '-']).map_or(3, |i| i + 1);
            out.push_str(&word[..keep.min(word.len())]);
            out.push_str("<redacted>");
        } else {
            out.push_str(word);
        }
    }
    // Also cover other provider keys, quoted text and shell assignments.
    match jcode_provider_metadata::redact_key_tokens(&out) {
        std::borrow::Cow::Borrowed(_) => out,
        std::borrow::Cow::Owned(masked) => masked,
    }
}

fn preview(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = redact(&flat);
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn read_ledger(tenant_dir: &Path) -> Option<Ledger> {
    let path = tenant_dir.join(LEDGER);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_LEDGER_BYTES {
        return None;
    }
    // Old ledgers predate some of the key prefixes. Redact the operator view
    // on read too, without modifying historical tenant data on disk.
    let mut ledger: Ledger = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    for event in &mut ledger.events {
        event.detail = redact(&event.detail);
    }
    if let Some(feedback) = &mut ledger.feedback {
        feedback.comment = redact(&feedback.comment);
    }
    Some(ledger)
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn scoped_ledger(store: &TenantStore) -> Result<Option<Ledger>> {
    use std::io::Read;
    let file = match store.scoped_reader(LEDGER) {
        Ok(file) => file,
        Err(e) if missing(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(MAX_LEDGER_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_LEDGER_BYTES,
        "oversized onboarding ledger"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn scoped_sessions(store: &TenantStore) -> Result<SessionFiles> {
    #[cfg(unix)]
    if !store.tenant_id().is_local() {
        let dir = match store.open_sessions_dir() {
            Ok(dir) => dir,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SessionFiles::default());
            }
            Err(e) => return Err(e.into()),
        };
        let mut out = SessionFiles::default();
        for entry in rustix::fs::Dir::read_from(&dir)?.take(10_002) {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            out.observe(name);
        }
        return Ok(out.sorted_by_id());
    }
    Ok(session_files(store.root()))
}

/// Read-modify-write under a file lock shared by every gateway generation.
fn update(store: &TenantStore, op: impl FnOnce(&mut Ledger, &SessionFiles)) -> Result<()> {
    let lock = store.scoped_lock_file(LOCK)?;
    lock.lock()?;
    let files = scoped_sessions(store)?;
    let mut ledger = scoped_ledger(store)?.unwrap_or_else(|| Ledger {
        tracked_since_unix_s: now_unix_s(),
        ..Ledger::default()
    });
    op(&mut ledger, &files);
    if ledger.events.len() > MAX_EVENTS {
        // Keep the first contact and the most recent history.
        let excess = ledger.events.len() - MAX_EVENTS;
        ledger.events.drain(1..1 + excess);
    }
    while ledger.sessions.len() > MAX_SESSIONS {
        let Some(first) = ledger.sessions.keys().next().cloned() else {
            break;
        };
        ledger.sessions.remove(&first);
    }
    store.replace_scoped(LEDGER, &serde_json::to_vec(&ledger)?)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperienceFeedback {
    pub rating: Option<u8>,
    #[serde(default)]
    pub comment: String,
}

// The TUI counts visible user prompts, not provider calls or tool rounds.
// Claim once under the cross-process lock even if several clients are attached.
pub(super) fn claim_invitation(store: &TenantStore, session: &str) -> Result<bool> {
    let eligible = |ledger: &Ledger| {
        ledger.feedback.is_none()
            && ledger.survey_sessions.iter().any(|s| s == session)
            && !ledger.feedback_invited.iter().any(|s| s == session)
    };
    if !scoped_ledger(store)?.as_ref().is_some_and(eligible) {
        return Ok(false);
    }
    let mut claimed = false;
    update(store, |ledger, _| {
        if eligible(ledger) {
            ledger.feedback_invited.push(session.to_owned());
            claimed = true;
        }
    })?;
    Ok(claimed)
}

/// Only the authenticated runtime's tool can write the account-linked response.
pub fn submit_feedback(store: &TenantStore, mut feedback: ExperienceFeedback) -> Result<()> {
    anyhow::ensure!(
        feedback.rating.is_none_or(|r| (1..=5).contains(&r)),
        "Invalid rating"
    );
    feedback
        .comment
        .retain(|c| !c.is_control() || c.is_whitespace());
    feedback.comment = preview(&feedback.comment, 1800);
    anyhow::ensure!(!feedback.comment.is_empty(), "Empty feedback");
    update(store, |ledger, _| ledger.feedback = Some(feedback))
}

fn log_err(result: Result<()>) {
    if let Err(error) = result {
        crate::gateway::oplog::log(format!("gateway onboarding ledger write failed: {error:#}"));
    }
}

pub(super) async fn off_worker<T: Send + 'static>(
    store: &TenantStore,
    op: impl FnOnce(&TenantStore) -> T + Send + 'static,
) -> Option<T> {
    let store = store.clone();
    match tokio::task::spawn_blocking(move || op(&store)).await {
        Ok(value) => Some(value),
        Err(error) => {
            crate::gateway::oplog::log(format!("gateway onboarding ledger task failed: {error}"));
            None
        }
    }
}

pub(super) async fn login_event(store: &TenantStore, kind: &'static str, detail: String) {
    off_worker(store, move |store| record_event(store, kind, None, &detail)).await;
}

pub(super) async fn submit(store: &TenantStore, session: &str, provider: &str, prompt: &str) {
    let session = session.to_owned();
    let (provider, prompt) = (provider.to_owned(), prompt.to_owned());
    off_worker(store, move |store| {
        record_submission(store, &session, &provider, &prompt);
    })
    .await;
}

pub(super) async fn invite(store: &TenantStore, session: &str) -> bool {
    let session = session.to_owned();
    off_worker(store, move |store| {
        claim_invitation(store, &session).unwrap_or(false)
    })
    .await
    .unwrap_or(false)
}

/// Record an event that only matters while the tenant has never completed a
/// turn. No-op afterwards, so steady-state traffic never touches the ledger.
pub(super) fn record_event(store: &TenantStore, kind: &str, session: Option<&str>, detail: &str) {
    if scoped_sessions(store).is_ok_and(|s| !s.transcripts.is_empty()) {
        return;
    }
    log_err(update(store, |ledger, files| {
        if files.transcripts.is_empty() {
            ledger.events.push(OnboardingEvent {
                at_unix_s: now_unix_s(),
                kind: kind.to_owned(),
                session_id: session.map(str::to_owned),
                detail: preview(detail, 300),
            });
        }
    }));
}

/// Call before the turn checkpoint is written so a session's first submission
/// is observable. Fixes the session's onboarding verdict exactly once.
pub(super) fn record_submission(store: &TenantStore, session: &str, provider: &str, prompt: &str) {
    let Ok(files) = scoped_sessions(store) else {
        return;
    };
    let first_submission = !files.checkpoints.iter().any(|s| s == session)
        && !files.transcripts.iter().any(|s| s == session);
    let onboarding = files.transcripts.is_empty();
    if !first_submission && !onboarding {
        return;
    }
    log_err(update(store, |ledger, files| {
        let onboarding = files.transcripts.is_empty();
        if first_submission {
            // Never treat an existing tenant's next session as their first after an upgrade.
            if ledger.survey_sessions.len() < 2
                && !ledger.sessions.contains_key(session)
                && (!ledger.survey_sessions.is_empty()
                    || (ledger.sessions.is_empty()
                        && files.transcripts.is_empty()
                        && files.checkpoints.is_empty()))
            {
                ledger.survey_sessions.push(session.to_owned());
            }
            ledger
                .sessions
                .entry(session.to_owned())
                .or_insert(onboarding);
        }
        if onboarding {
            ledger.events.push(OnboardingEvent {
                at_unix_s: now_unix_s(),
                kind: "submitted".into(),
                session_id: Some(session.to_owned()),
                detail: format!("{provider} · {}", preview(prompt, 160)),
            });
        }
    }));
}

/// Record a turn outcome. `session_turn` is the 1-based completed-turn count
/// for this session on success.
pub(super) fn record_outcome(
    store: &TenantStore,
    session: &str,
    status: &str,
    detail: &str,
    latency_ms: u64,
    session_turn: Option<u64>,
) {
    let ok = status.starts_with("200");
    if ok {
        let Ok(files) = scoped_sessions(store) else {
            return;
        };
        let exact_first = session_turn == Some(1)
            && files.transcripts.len() == 1
            && files.transcripts[0] == session;
        let Ok(Some(ledger)) = scoped_ledger(store) else {
            if exact_first {
                log_err(update(store, |l, _| {
                    mark_completed(l, session, latency_ms, true)
                }));
            }
            return;
        };
        if ledger.first_completed_turn_unix_s.is_none() && !ledger.completion_untracked {
            log_err(update(store, |l, _| {
                mark_completed(l, session, latency_ms, exact_first)
            }));
        }
        return;
    }
    record_event(
        store,
        "failed",
        Some(session),
        &format!("{status}: {detail} ({}s)", latency_ms / 1000),
    );
}

fn mark_completed(ledger: &mut Ledger, session: &str, latency_ms: u64, exact: bool) {
    if ledger.first_completed_turn_unix_s.is_some() || ledger.completion_untracked {
        return;
    }
    if exact {
        ledger.first_completed_turn_unix_s = Some(now_unix_s());
        ledger.events.push(OnboardingEvent {
            at_unix_s: now_unix_s(),
            kind: "completed".into(),
            session_id: Some(session.to_owned()),
            detail: format!("first completed turn ({}s)", latency_ms / 1000),
        });
    } else {
        ledger.completion_untracked = true;
    }
}

#[derive(serde::Deserialize)]
struct CheckpointPreview {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    provider: String,
    #[serde(default, alias = "unfinished")]
    in_flight: bool,
    #[serde(default)]
    updated_at_unix_s: u64,
}

fn reconstruct(tenant_dir: &Path, checkpoints: &[String]) -> Vec<OnboardingEvent> {
    let mut rows: Vec<(String, CheckpointPreview)> = checkpoints
        .iter()
        .filter_map(|id| {
            let path = tenant_dir
                .join("sessions")
                .join(format!("{id}.checkpoint.json"));
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.is_file() || meta.len() > MAX_CHECKPOINT_BYTES {
                return None;
            }
            let row = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            Some((id.clone(), row))
        })
        .collect();
    // Break timestamp ties before applying the limit, then emit oldest first.
    rows.sort_unstable_by(|(id_a, a), (id_b, b)| {
        (b.updated_at_unix_s, id_b).cmp(&(a.updated_at_unix_s, id_a))
    });
    rows.truncate(MAX_RECONSTRUCTED);
    let mut events = Vec::new();
    for (id, c) in rows.into_iter().rev() {
        events.push(OnboardingEvent {
            at_unix_s: c.updated_at_unix_s,
            kind: "submitted".into(),
            session_id: Some(id.clone()),
            detail: format!("{} · {}", c.provider, preview(&c.prompt, 160)),
        });
        if c.in_flight {
            events.push(OnboardingEvent {
                at_unix_s: c.updated_at_unix_s,
                kind: "no_reply".into(),
                session_id: Some(id),
                detail: "turn never finished (no reply, no recorded error)".into(),
            });
        }
    }
    events
}

pub(super) fn snapshot_tenant(tenant_id: &str, tenant_dir: &Path) -> TenantOnboardingSnapshot {
    let files = session_files(tenant_dir);
    let ledger = read_ledger(tenant_dir);
    let mut submitted: Vec<String> = files.checkpoints.clone();
    for id in &files.transcripts {
        if !submitted.contains(id) {
            submitted.push(id.clone());
        }
    }
    let never_completed = files.transcripts.is_empty();
    let mut onboarding = Vec::new();
    let mut regular = Vec::new();
    for id in &submitted {
        match ledger.as_ref().and_then(|l| l.sessions.get(id)) {
            Some(true) => onboarding.push(id.clone()),
            Some(false) => regular.push(id.clone()),
            // Legacy: provable only when no turn ever completed, or this was
            // the tenant's only session ever.
            None if never_completed || submitted.len() == 1 => onboarding.push(id.clone()),
            None => {}
        }
    }
    let live_events = ledger
        .as_ref()
        .map(|l| l.events.clone())
        .unwrap_or_default();
    let reconstructed = live_events.is_empty() && never_completed && !files.checkpoints.is_empty();
    let events = if reconstructed {
        reconstruct(tenant_dir, &files.checkpoints)
    } else {
        live_events
    };
    TenantOnboardingSnapshot {
        tenant_id: tenant_id.to_owned(),
        feedback: ledger.as_ref().and_then(|l| l.feedback.clone()),
        state: if !never_completed {
            "completed"
        } else if submitted.is_empty() {
            "not_started"
        } else {
            "stuck"
        }
        .into(),
        tracked_since_unix_s: ledger.as_ref().map(|l| l.tracked_since_unix_s),
        first_completed_turn_unix_s: ledger.as_ref().and_then(|l| l.first_completed_turn_unix_s),
        onboarding_sessions: onboarding,
        regular_sessions: regular,
        completed_sessions: files.transcripts.len(),
        submitted_sessions: submitted.len(),
        reconstructed,
        events,
    }
}

fn sample(root: &Path) -> Vec<TenantOnboardingSnapshot> {
    let Ok(dir) = std::fs::read_dir(root.join("tenants")) else {
        return Vec::new();
    };
    let mut out: Vec<_> = dir
        .take(1024)
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_owned();
            TenantId::remote(&id).ok()?;
            entry
                .file_type()
                .ok()?
                .is_dir()
                .then(|| snapshot_tenant(&id, &entry.path()))
        })
        .collect();
    out.sort_unstable_by(|a, b| a.tenant_id.cmp(&b.tenant_id));
    out
}

/// Background refreshed so status requests never block on tenant disk scans.
#[derive(Default)]
pub(super) struct OnboardingCache {
    attempted: Option<Instant>,
    pending: Option<std::sync::mpsc::Receiver<Vec<TenantOnboardingSnapshot>>>,
    rows: Vec<TenantOnboardingSnapshot>,
}

impl OnboardingCache {
    pub(super) fn get(&mut self, admin: bool, root: &Path) -> Vec<TenantOnboardingSnapshot> {
        if !admin {
            return Vec::new();
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(rows) => self.rows = rows,
                Err(std::sync::mpsc::TryRecvError::Empty) => return self.rows.clone(),
                Err(_) => {}
            }
            self.pending = None;
        }
        if self
            .attempted
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(10))
        {
            self.attempted = Some(Instant::now());
            let (tx, rx) = std::sync::mpsc::channel();
            let root = root.to_owned();
            if std::thread::Builder::new()
                .name("tenant-onboarding".into())
                .spawn(move || {
                    let _ = tx.send(sample(&root));
                })
                .is_ok()
            {
                self.pending = Some(rx);
            }
        }
        self.rows.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn session_files_are_ordered_by_id_for_local_and_hosted_stores() {
        let root = tempfile::tempdir().unwrap();
        for tenant in [TenantId::Local, TenantId::remote("a").unwrap()] {
            let store = TenantStore::for_tenant(root.path(), tenant).unwrap();
            for id in ["z", "c", "a", "b"] {
                store
                    .write_scoped(format!("sessions/{id}.json"), b"{}")
                    .unwrap();
                store
                    .write_scoped(format!("sessions/{id}.checkpoint.json"), b"{}")
                    .unwrap();
            }
            let files = scoped_sessions(&store).unwrap();
            assert_eq!(files.checkpoints, ["a", "b", "c", "z"]);
            assert_eq!(files.transcripts, ["a", "b", "c", "z"]);
        }
    }

    #[test]
    fn tied_checkpoints_reconstruct_in_id_order_across_the_limit() {
        let root = tempfile::tempdir().unwrap();
        let mut ids: Vec<_> = (0..=MAX_RECONSTRUCTED)
            .map(|i| format!("s{i:02}"))
            .collect();
        for id in &ids {
            write(
                root.path(),
                &format!("sessions/{id}.checkpoint.json"),
                r#"{"updated_at_unix_s":7}"#,
            );
        }
        let events = reconstruct(root.path(), &ids);
        let retained: Vec<_> = events
            .iter()
            .map(|e| e.session_id.as_ref().unwrap())
            .collect();
        assert_eq!(retained, ids[1..].iter().collect::<Vec<_>>());
        ids.reverse();
        assert_eq!(events, reconstruct(root.path(), &ids));
        assert_eq!(events, snapshot_tenant("t", root.path()).events);
    }

    #[test]
    fn invitations_follow_submission_order_and_stop_after_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let tenant =
            |id| TenantStore::for_tenant(dir.path(), TenantId::remote(id).unwrap()).unwrap();
        let a = tenant("a");
        for id in ["z", "z", "b", "a"] {
            record_submission(&a, id, "test", "");
        }
        assert!(claim_invitation(&a, "z").unwrap());
        assert!(!claim_invitation(&a, "z").unwrap());
        assert!(claim_invitation(&a, "b").unwrap());
        assert!(!claim_invitation(&a, "a").unwrap());
        let b = tenant("b");
        record_submission(&b, "s", "test", "");
        submit_feedback(
            &b,
            ExperienceFeedback {
                rating: Some(4),
                comment: "nice\nsetup sk-1234567890123456".into(),
            },
        )
        .unwrap();
        assert!(!claim_invitation(&b, "s").unwrap());
        assert_eq!(
            snapshot_tenant("b", b.root()).feedback.unwrap().comment,
            "nice setup sk-<redacted>"
        );
        assert!(snapshot_tenant("a", a.root()).feedback.is_none());
        let old = tenant("old");
        old.write_scoped("sessions/prior.json", b"{}").unwrap();
        record_submission(&old, "next", "test", "");
        assert!(!claim_invitation(&old, "next").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn linked_onboarding_data_never_affects_another_tenant() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let tenant =
            |id| TenantStore::for_tenant(root.path(), TenantId::remote(id).unwrap()).unwrap();
        let a = tenant("a");
        let b = tenant("b");
        record_event(&b, "grant", None, "private");
        let original = b.read_scoped(LEDGER).unwrap();
        std::fs::create_dir(a.root()).unwrap();
        symlink(b.root().join(LEDGER), a.root().join(LEDGER)).unwrap();
        assert!(update(&a, |_, _| panic!("foreign ledger accepted")).is_err());
        assert_eq!(b.read_scoped(LEDGER).unwrap(), original);
        b.write_scoped("sessions/private.json", b"{}").unwrap();
        symlink(b.sessions_dir(), a.sessions_dir()).unwrap();
        assert!(scoped_sessions(&a).is_err());
    }

    #[test]
    fn oversized_ledger_is_not_overwritten_on_read_failure() {
        let root = tempfile::tempdir().unwrap();
        let store = TenantStore::for_tenant(root.path(), TenantId::remote("a").unwrap()).unwrap();
        let bytes = vec![b' '; MAX_LEDGER_BYTES as usize + 1];
        store.write_scoped(LEDGER, &bytes).unwrap();
        assert!(update(&store, |_, _| panic!("unexpected update")).is_err());
        assert_eq!(store.read_scoped(LEDGER).unwrap(), bytes);
    }

    #[tokio::test]
    async fn live_sessions_are_classified_at_first_submission() {
        let dir = tempfile::tempdir().unwrap();
        let store = TenantStore::for_tenant(dir.path(), TenantId::remote("t").unwrap()).unwrap();
        let t = store.root();
        record_event(&store, "grant", None, "anthropic uploaded=0");
        let worker = std::thread::current().id();
        let writer = off_worker(&store, |store| {
            record_submission(store, "s1", "anthropic", "hi");
            std::thread::current().id()
        })
        .await
        .unwrap();
        assert_ne!(worker, writer);
        write(
            t,
            "sessions/s1.checkpoint.json",
            r#"{"prompt":"hi","in_flight":true}"#,
        );
        record_outcome(&store, "s1", "409 Conflict", "not in vault", 1200, None);
        record_submission(&store, "s2", "anthropic", "again");
        write(t, "sessions/s2.checkpoint.json", "{}");
        write(t, "sessions/s2.json", "{}");
        record_outcome(&store, "s2", "200 OK", "", 3000, Some(1));
        record_submission(&store, "s3", "openai", "later work");
        let snap = snapshot_tenant("t", t);
        assert_eq!(snap.state, "completed");
        assert_eq!(snap.onboarding_sessions, vec!["s1", "s2"]);
        assert!(snap.first_completed_turn_unix_s.is_some());
        let kinds: Vec<_> = snap.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["grant", "submitted", "failed", "submitted", "completed"]
        );
        // s3 began after the first completion: recorded as regular once its
        // checkpoint exists, and generated no onboarding event.
        write(t, "sessions/s3.checkpoint.json", "{}");
        let snap = snapshot_tenant("t", t);
        assert_eq!(snap.regular_sessions, vec!["s3"]);
        assert!(!snap.onboarding_sessions.contains(&"s3".to_string()));
    }

    #[test]
    fn legacy_tenants_are_classified_only_when_disk_proves_it() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path();
        write(
            t,
            "sessions/a.checkpoint.json",
            r#"{"prompt":"irm https://jcode.sh/install.ps1 | iex","provider":"anthropic","in_flight":true,"updated_at_unix_s":5}"#,
        );
        write(
            t,
            "sessions/b.checkpoint.json",
            r#"{"prompt":"jck_live_abcdefghijklmnopqrstuvwxyz","provider":"anthropic","in_flight":true,"updated_at_unix_s":9}"#,
        );
        let snap = snapshot_tenant("t", t);
        assert_eq!(snap.state, "stuck");
        assert!(snap.reconstructed);
        assert_eq!(snap.onboarding_sessions.len(), 2);
        assert_eq!(snap.events.len(), 4);
        assert!(snap.events.iter().all(|e| !e.detail.contains("abcdefghij")));
        assert_eq!(snap.events.last().unwrap().kind, "no_reply");

        // Two sessions and a completion before tracking: unknown, not guessed.
        write(t, "sessions/a.json", "{}");
        let snap = snapshot_tenant("t", t);
        assert_eq!(snap.state, "completed");
        assert!(snap.onboarding_sessions.is_empty() && snap.regular_sessions.is_empty());
    }

    #[test]
    fn completions_seen_out_of_order_are_not_called_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = TenantStore::for_tenant(dir.path(), TenantId::remote("t").unwrap()).unwrap();
        let t = store.root();
        record_submission(&store, "s1", "anthropic", "hi");
        // Another generation completed two sessions without this ledger.
        write(t, "sessions/s0.json", "{}");
        write(t, "sessions/s1.json", "{}");
        record_outcome(&store, "s1", "200 OK", "", 10, Some(1));
        let snap = snapshot_tenant("t", t);
        assert_eq!(snap.first_completed_turn_unix_s, None);
        assert!(snap.events.iter().all(|e| e.kind != "completed"));
    }

    #[test]
    fn masks_tokens_in_new_and_preexisting_onboarding_views() {
        let dir = tempfile::tempdir().unwrap();
        let store = TenantStore::for_tenant(dir.path(), TenantId::remote("t").unwrap()).unwrap();
        let key = "hf_0123456789abcdefghijklmnop";
        record_submission(&store, "s", "openai", key);
        let bytes = store.read_scoped(LEDGER).unwrap();
        let mut old: Ledger = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(old.events[0].detail, "openai · hf_[redacted]");
        old.events[0].detail = format!("openai · {key}");
        old.feedback = Some(ExperienceFeedback {
            rating: None,
            comment: format!("token={key}"),
        });
        let original = serde_json::to_vec(&old).unwrap();
        store.replace_scoped(LEDGER, &original).unwrap();
        let snapshot = snapshot_tenant("t", store.root());
        assert!(!serde_json::to_string(&snapshot).unwrap().contains(key));
        assert_eq!(snapshot.events[0].detail, "openai · hf_[redacted]");
        assert_eq!(store.read_scoped(LEDGER).unwrap(), original);
    }

    #[test]
    fn redacts_pasted_keys() {
        assert_eq!(
            redact("my key jck_live_0123456789abcdef ok"),
            "my key jck_<redacted> ok"
        );
        assert_eq!(redact("sk-ant-api03-aaaaaaaaaaaaaa"), "sk-<redacted>");
        assert_eq!(redact("short sk-x"), "short sk-x");
    }
}
