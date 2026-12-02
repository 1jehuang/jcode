// Purpose: Persist transient handoff snapshots of unsaved live sessions across in-place server reloads.
//! Transient handoff for live unpersisted sessions across in-place server reloads.
//!
//! Fresh empty sessions live only in daemon memory so empty windows do not
//! clutter `~/.jcode/sessions/`. An in-place reload (`exec`) discards daemon
//! memory, which previously caused reconnecting clients (`jcode-desktop`,
//! `jcode-ios`, SDK, SSH remote TUI) to hit `Unknown session` permanently.
//!
//! Handoff snapshots are stored under `~/.jcode/reload-sessions/` (outside
//! `sessions/`), expire automatically, and are deleted once the session either
//! saves its first durable snapshot or closes unused.

use super::{Session, SessionStartupStub, SessionStatus, session_exists};
use crate::storage;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const RELOAD_HANDOFF_MAX_AGE: Duration = Duration::from_secs(60 * 60);

fn is_valid_handoff_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains('/')
        && !session_id.contains('\\')
        && !session_id.contains("..")
}

fn handoff_dir() -> Result<PathBuf> {
    Ok(storage::jcode_dir()?.join("reload-sessions"))
}

fn handoff_path(session_id: &str) -> Result<Option<PathBuf>> {
    if !is_valid_handoff_session_id(session_id) {
        return Ok(None);
    }
    Ok(Some(handoff_dir()?.join(format!("{session_id}.json"))))
}

fn file_is_expired(path: &Path, now: SystemTime) -> bool {
    let modified = match std::fs::metadata(path).and_then(|metadata| metadata.modified()) {
        Ok(modified) => modified,
        Err(error) => {
            crate::logging::debug(&format!(
                "Cannot stat reload handoff {}: {error}",
                path.display()
            ));
            return false;
        }
    };
    match now.duration_since(modified) {
        Ok(age) => age >= RELOAD_HANDOFF_MAX_AGE,
        // A future timestamp is fresh, not expired.
        Err(_) => false,
    }
}

fn remove_file(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot remove reload handoff {}: {error}",
                path.display()
            ));
            false
        }
    }
}

fn remove_files(path: &Path) -> bool {
    let mut removed_primary = false;
    for candidate in [path.to_path_buf(), path.with_extension("bak")] {
        let removed = remove_file(&candidate);
        if candidate == path {
            removed_primary = removed;
        }
    }
    removed_primary
}

pub fn save_reload_handoff(session: &Session) -> Result<()> {
    let Some(path) = handoff_path(&session.id)? else {
        anyhow::bail!("invalid session id for reload handoff: {}", session.id);
    };
    let mut handoff = session.clone();
    // Idle unpersisted sessions carried across reload must never look like a
    // crashed or mid-turn interrupted session when clients reattach.
    handoff.status = SessionStatus::Closed;
    storage::write_json(&path, &handoff)
}

pub fn has_reload_handoff(session_id: &str) -> bool {
    let Ok(Some(path)) = handoff_path(session_id) else {
        return false;
    };
    if !path.exists() {
        return false;
    }
    if file_is_expired(&path, SystemTime::now()) {
        remove_files(&path);
        return false;
    }
    true
}

pub fn load_reload_handoff(session_id: &str) -> Result<Option<Session>> {
    let Some(path) = handoff_path(session_id)? else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    if file_is_expired(&path, SystemTime::now()) {
        remove_files(&path);
        return Ok(None);
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut session: Session = serde_json::from_slice(&bytes)?;
    // Keep snapshot_exists = false so empty sessions stay memory-only until
    // the user sends a real message or explicitly persists the session.
    session.reset_persist_state(false);
    session.refresh_agent_model_overrides()?;
    Ok(Some(session))
}

pub fn load_reload_handoff_startup_stub(session_id: &str) -> Result<Option<Session>> {
    let Some(path) = handoff_path(session_id)? else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    if file_is_expired(&path, SystemTime::now()) {
        remove_files(&path);
        return Ok(None);
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let stub: SessionStartupStub = serde_json::from_slice(&bytes)?;
    let mut session = Session::session_from_startup_stub(stub);
    session.reset_persist_state(false);
    session.refresh_agent_model_overrides()?;
    Ok(Some(session))
}

pub fn remove_reload_handoff(session_id: &str) {
    if let Ok(Some(path)) = handoff_path(session_id) {
        remove_files(&path);
    }
}

pub fn prune_expired_reload_handoffs() -> usize {
    prune_reload_handoffs_at(SystemTime::now())
}

fn prune_reload_handoffs_at(now: SystemTime) -> usize {
    let Ok(dir) = handoff_dir() else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|ext| ext.to_str());
        if ext == Some("bak") {
            let primary = path.with_extension("json");
            if !primary.exists() || file_is_expired(&path, now) {
                removed += usize::from(remove_file(&path));
            }
            continue;
        }
        if ext != Some("json") {
            continue;
        }
        let persisted_elsewhere = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(session_exists);
        if persisted_elsewhere || file_is_expired(&path, now) {
            removed += usize::from(remove_files(&path));
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ContentBlock, Role};

    #[test]
    fn handoff_cleanup_reports_only_successful_primary_removals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.json");
        assert!(!remove_files(&path));
        std::fs::write(path.with_extension("bak"), "backup").unwrap();
        assert!(!remove_files(&path));
        assert!(!path.with_extension("bak").exists());
        std::fs::create_dir(&path).unwrap();
        assert!(!remove_files(&path));
        assert!(path.is_dir());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "snapshot").unwrap();
        assert!(remove_files(&path));
        assert!(!path.exists());
    }

    #[test]
    fn handoff_future_timestamp_and_metadata_failure_are_not_expired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.json");
        assert!(!file_is_expired(&path, SystemTime::now()));
        std::fs::write(&path, "snapshot").unwrap();
        assert!(!file_is_expired(&path, SystemTime::UNIX_EPOCH));
    }

    struct IsolatedHome {
        _dir: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl IsolatedHome {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let prev = std::env::var_os("JCODE_HOME");
            crate::env::set_var("JCODE_HOME", dir.path());
            Self { _dir: dir, prev }
        }
    }

    impl Drop for IsolatedHome {
        fn drop(&mut self) {
            if let Some(prev) = &self.prev {
                crate::env::set_var("JCODE_HOME", prev);
            } else {
                crate::env::remove_var("JCODE_HOME");
            }
        }
    }

    #[test]
    fn reload_handoff_roundtrips_empty_session_without_polluting_sessions_dir() {
        let _lock = storage::lock_test_env();
        let _home = IsolatedHome::new();

        let mut session = Session::create(None, None);
        session.working_dir = Some("/workspace/jcode-desktop".to_string());
        session.model = Some("gemini-4-neon-low".to_string());
        session.provider_key = Some("antigravity".to_string());
        session.ensure_initial_session_context_message();
        assert!(!session_exists(&session.id));

        save_reload_handoff(&session).expect("save handoff");
        assert!(!session_exists(&session.id));
        assert!(has_reload_handoff(&session.id));

        let stub = Session::load_startup_stub(&session.id).expect("load stub from handoff");
        assert_eq!(
            stub.working_dir.as_deref(),
            Some("/workspace/jcode-desktop")
        );
        assert_eq!(stub.model.as_deref(), Some("gemini-4-neon-low"));

        let mut resumed = Session::load_for_resume(&session.id).expect("resume from handoff");
        assert_eq!(
            resumed.working_dir.as_deref(),
            Some("/workspace/jcode-desktop")
        );
        assert_eq!(resumed.model.as_deref(), Some("gemini-4-neon-low"));
        assert_eq!(resumed.provider_key.as_deref(), Some("antigravity"));
        assert!(matches!(resumed.status, SessionStatus::Closed));

        // Saving an untouched empty resumed session must not create a file in sessions/.
        resumed.save().expect("save empty resumed session");
        assert!(!session_exists(&session.id));
        assert!(has_reload_handoff(&session.id));

        // Once a real visible message arrives, durable save writes sessions/ and removes handoff.
        resumed.add_message(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello after reload".to_string(),
                cache_control: None,
            }],
        );
        resumed.save().expect("save real message");
        assert!(session_exists(&session.id));
        assert!(!has_reload_handoff(&session.id));
    }

    #[test]
    fn reload_handoff_never_hides_corrupt_persisted_session() {
        let _lock = storage::lock_test_env();
        let _home = IsolatedHome::new();

        let mut session = Session::create(None, None);
        session.working_dir = Some("/workspace/handoff".to_string());
        save_reload_handoff(&session).expect("save handoff");

        let persisted_path = super::super::session_path(&session.id).expect("session path");
        std::fs::create_dir_all(persisted_path.parent().unwrap()).unwrap();
        std::fs::write(&persisted_path, "{corrupt json").unwrap();

        assert!(Session::load_startup_stub(&session.id).is_err());
        assert!(Session::load_for_resume(&session.id).is_err());
    }

    #[test]
    fn reload_handoff_prunes_expired_and_persisted_entries() {
        let _lock = storage::lock_test_env();
        let _home = IsolatedHome::new();

        let mut session = Session::create(None, None);
        session.working_dir = Some("/workspace/expire".to_string());
        save_reload_handoff(&session).expect("save handoff");
        assert!(has_reload_handoff(&session.id));

        let future = SystemTime::now() + RELOAD_HANDOFF_MAX_AGE + Duration::from_secs(1);
        assert_eq!(prune_reload_handoffs_at(future), 1);
        assert!(!has_reload_handoff(&session.id));
    }
}
