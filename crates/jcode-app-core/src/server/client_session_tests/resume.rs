use super::*;
use crate::transport::WriteHalf;
use anyhow::{Result, anyhow};

// Callers hold storage::lock_test_env() for this guard's entire lifetime.
// Runtime isolation alone is insufficient: Agent::new_with_session persists
// history and active-PID markers under JCODE_HOME, where a real daemon could
// discover the fixture and resume its pending user message after a reload.
struct ResumeTestEnvironment {
    previous_home: Option<std::ffi::OsString>,
    previous_runtime: Option<std::ffi::OsString>,
    home: tempfile::TempDir,
    _runtime: tempfile::TempDir,
}

impl ResumeTestEnvironment {
    fn new() -> Result<Self> {
        // Allocate both directories before changing the environment so even
        // setup errors leave the caller's settings intact.
        let home = tempfile::TempDir::new()?;
        let runtime = tempfile::TempDir::new()?;
        let previous_home = std::env::var_os("JCODE_HOME");
        let previous_runtime = std::env::var_os("JCODE_RUNTIME_DIR");
        crate::env::set_var("JCODE_HOME", home.path());
        crate::env::set_var("JCODE_RUNTIME_DIR", runtime.path());
        Ok(Self {
            previous_home,
            previous_runtime,
            home,
            _runtime: runtime,
        })
    }
}

impl Drop for ResumeTestEnvironment {
    fn drop(&mut self) {
        for (key, previous) in [
            ("JCODE_HOME", &self.previous_home),
            ("JCODE_RUNTIME_DIR", &self.previous_runtime),
        ] {
            match previous {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[test]
fn resume_environment_isolates_persisted_sessions_and_restores_directories() -> Result<()> {
    let _guard = crate::storage::lock_test_env();
    let original_home = std::env::var_os("JCODE_HOME");
    let original_runtime = std::env::var_os("JCODE_RUNTIME_DIR");
    {
        let parent = ResumeTestEnvironment::new()?;
        let parent_runtime = std::env::var_os("JCODE_RUNTIME_DIR");
        let isolated_home;
        {
            let isolated = ResumeTestEnvironment::new()?;
            isolated_home = isolated.home.path().to_path_buf();
            assert_eq!(crate::storage::jcode_dir()?, isolated_home);
            assert_ne!(std::env::var_os("JCODE_RUNTIME_DIR"), parent_runtime);
            let mut session = crate::session::Session::create_with_id(
                "session_resume_isolation".to_string(),
                None,
                None,
            );
            session.add_message(
                crate::message::Role::User,
                vec![ContentBlock::Text {
                    text: "isolated resume history".to_string(),
                    cache_control: None,
                }],
            );
            session.save()?;
            let restored = crate::session::Session::load(&session.id)?;
            assert_eq!(restored.id, session.id);
            assert_eq!(restored.messages.len(), 1);
            assert!(
                isolated_home
                    .join("sessions/session_resume_isolation.json")
                    .is_file()
            );
        }
        assert!(!isolated_home.exists());
        assert_eq!(crate::storage::jcode_dir()?, parent.home.path());
        assert_eq!(std::env::var_os("JCODE_RUNTIME_DIR"), parent_runtime);
        assert!(
            !parent
                .home
                .path()
                .join("sessions/session_resume_isolation.json")
                .exists()
        );
    }
    assert_eq!(std::env::var_os("JCODE_HOME"), original_home);
    assert_eq!(std::env::var_os("JCODE_RUNTIME_DIR"), original_runtime);
    Ok(())
}

#[test]
fn resume_environment_restores_set_and_unset_directories_after_unwind() -> Result<()> {
    let _guard = crate::storage::lock_test_env();
    let parent = ResumeTestEnvironment::new()?;
    for initially_set in [true, false] {
        for key in ["JCODE_HOME", "JCODE_RUNTIME_DIR"] {
            if initially_set {
                crate::env::set_var(key, parent.home.path());
            } else {
                crate::env::remove_var(key);
            }
        }
        let previous_home = std::env::var_os("JCODE_HOME");
        let previous_runtime = std::env::var_os("JCODE_RUNTIME_DIR");
        let result = std::panic::catch_unwind(|| {
            let _environment = ResumeTestEnvironment::new().expect("test environment");
            panic!("exercise environment cleanup after a test failure");
        });
        assert!(result.is_err());
        assert_eq!(std::env::var_os("JCODE_HOME"), previous_home);
        assert_eq!(std::env::var_os("JCODE_RUNTIME_DIR"), previous_runtime);
    }
    Ok(())
}

fn test_writer() -> Result<(Arc<Mutex<WriteHalf>>, crate::transport::Stream)> {
    let (stream_a, stream_b) = crate::transport::stream_pair().map_err(|e| anyhow!(e))?;
    let (_reader, writer_half) = stream_a.into_split();
    Ok((Arc::new(Mutex::new(writer_half)), stream_b))
}

include!("resume/multiple_live_attach.rs");
include!("resume/busy_existing_attach.rs");
include!("resume/reconnect_takeover_with_history.rs");
include!("resume/attach_without_local_history.rs");
include!("resume/different_client_attach.rs");
include!("resume/live_events_before_history.rs");
include!("resume/same_client_takeover.rs");
