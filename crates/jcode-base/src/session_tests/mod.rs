use super::*;
use std::ffi::OsString;

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    crate::storage::lock_test_env()
}

struct EnvVarGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let prev = jcode_env::var_os(key);
        crate::env::set_var(key, value);
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = jcode_env::var_os(key);
        crate::env::remove_var(key);
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(prev) = &self.prev {
            crate::env::set_var(self.key, prev);
        } else {
            crate::env::remove_var(self.key);
        }
    }
}

#[path = "cases.rs"]
mod cases;

#[path = "client_instance_id.rs"]
mod client_instance_id;

#[path = "tool_image_decay.rs"]
mod tool_image_decay;

mod compaction_elision;
mod export_sharing;

#[test]
fn omitted_response_history_survives_journal_reload_and_rewind() -> anyhow::Result<()> {
    let _lock = lock_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let id = "omitted_response_history";
    let mut session = Session::create_with_id(id.into(), None, None);
    let legacy = serde_json::to_value(&session)?;
    assert!(legacy.get("omitted_response_after").is_none());
    let answer = |session: &mut Session, nanos: u64| -> anyhow::Result<()> {
        let receipt = serde_json::from_value(serde_json::json!({
            "input_tokens": 10, "output_tokens": 2, "metered_cost_nanos": nanos
        }))?;
        let content = Message::user("answer").content;
        session.add_message_ext(Role::Assistant, content, None, Some(receipt));
        Ok(())
    };
    // Large snapshots journal metadata-only changes.
    session.add_message(
        Role::User,
        Message::user(&"x".repeat(2 * 1024 * 1024)).content,
    );
    answer(&mut session, 3)?;
    session.add_message(Role::User, Message::user("gap").content);
    session.save()?;
    session.record_omitted_response()?;
    assert!(session_journal_path(id)?.exists());
    for restored in [Session::load(id)?, Session::load_for_remote_startup(id)?] {
        assert_eq!(restored.messages.len(), 3);
        assert!(restored.messages[2].token_usage.is_none());
        assert!(restored.has_omitted_response_since(3));
        assert_eq!(restored.token_usage_totals().complete_cost_nanos(), None);
    }

    answer(&mut session, 5)?;
    session.add_message(Role::User, Message::user("next").content);
    assert!(!session.has_omitted_response_since(5));
    answer(&mut session, 7)?;
    let history = session.messages.clone();
    session.replace_messages(history.clone()); // force a full snapshot
    session.save()?;
    let mut restored = Session::load_for_remote_startup(id)?;
    let costs: Vec<_> = render_messages(&restored)
        .into_iter()
        .filter(|row| row.role == "assistant")
        .map(|row| {
            row.response_stats
                .and_then(|stats| stats.metered_cost_nanos)
        })
        .collect();
    assert_eq!(costs, [Some(3), None, Some(7)]);
    assert_eq!(restored.token_usage_totals().messages_with_token_usage, 3);
    restored.truncate_messages(2);
    restored.add_message(Role::User, Message::user("replacement").content);
    answer(&mut restored, 11)?;
    assert_eq!(
        restored.token_usage_totals().complete_cost_nanos(),
        Some(14)
    );
    restored.replace_messages(history);
    assert!(restored.token_usage_totals().partial);
    Ok(())
}

#[test]
fn serverless_external_store_does_not_touch_local_transcripts_or_sidecars() -> anyhow::Result<()> {
    let _lock = lock_env();
    let home = tempfile::tempdir()?;
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let id = "hosted_fixture";
    let mut session = Session::create_with_id(id.into(), None, None);
    session.use_external_store();
    assert!(!session.ensure_initial_session_context_message());
    assert!(session.working_dir.is_none());
    session.mark_active();
    session.set_agent_model_override("swarm", Some("private".into()))?;
    session.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "hosted transcript".into(),
            cache_control: None,
        }],
    );
    session.save()?;
    session.clone().save_prepared()?;
    session.mark_closed();
    let snapshot = session_path(id)?;
    assert!(!snapshot.exists());
    assert!(!session_journal_path(id)?.exists());
    assert!(
        !snapshot
            .with_file_name(format!("{id}.agent-models.meta"))
            .exists()
    );
    let wire = serde_json::to_value(&session)?;
    assert!(wire.get("externally_stored").is_none());
    let mut resumed: Session = serde_json::from_value(wire)?;
    resumed.use_external_store();
    resumed.save_prepared()?;
    assert!(!snapshot.exists());
    let mut local = Session::create_with_id(id.into(), None, None);
    local.save_prepared()?;
    assert!(snapshot.exists());
    Ok(())
}
