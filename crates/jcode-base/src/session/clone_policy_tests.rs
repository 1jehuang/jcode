//! State-based child-policy regressions, called by session::clone_policy tests.
//! Outbound tree: populated Session -> child constructors -> save/load -> field assertions.
//! Inbound reuse: the same constructors serve local fork and daemon snapshot consumers.
use super::*;
use crate::message::{ContentBlock, Role};

fn with_home(f: impl FnOnce()) {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", temp.path());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    match previous {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

fn parent() -> Session {
    let mut parent =
        Session::create_with_id("clone_source".into(), None, Some("source title".into()));
    parent.system_prompt = Some(String::new());
    parent.agent_profile = Some(crate::agent_profile::AgentProfile {
        name: "worker".into(),
        instructions: "saved instructions".into(),
        instruction_sources: Vec::new(),
    });
    parent.improve_mode = Some(super::super::SessionImproveMode::RefactorPlan);
    parent.model = Some("future-model".into());
    parent.provider_key = Some("custom-provider".into());
    parent.route_api_method = Some("openai-compatible:custom-provider".into());
    parent.reasoning_effort = Some("high".into());
    parent.context_cap = Some(42_000);
    parent.planning_mode = true;
    parent.account_pins.insert(
        "openai".into(),
        super::super::AccountPin::new("account-a", Some("identity-a".into())),
    );
    parent.account_failover = Some(false);
    parent.account_failover_home = parent.account_pins.clone();
    parent.subagent_model = Some("worker-model".into());
    parent
        .agent_model_overrides
        .insert("review".into(), "inherit".into());
    parent.autoreview_enabled = Some(false);
    parent.autojudge_enabled = Some(true);
    parent.is_canary = true;
    parent.testing_build = Some("test-build".into());
    parent.is_debug = true;
    parent.working_dir = Some("/source/workspace".into());
    parent.original_working_dir = Some("/old/workspace".into());
    parent.provider_session_id = Some("upstream-source".into());
    parent.model_usage_turn_id = Some("source-turn".into());
    parent.migration_epoch = 9;
    parent.mark_saved(Some("bookmark".into()));
    parent.record_replay_display_message("system", None, "source replay");
    parent.add_message(
        Role::User,
        vec![ContentBlock::Text {
            text: "source prompt".into(),
            cache_control: None,
        }],
    );
    parent.compaction = Some(Arc::new(StoredCompactionState {
        summary_text: "source summary".into(),
        openai_encrypted_content: None,
        covers_up_to_turn: 1,
        original_turn_count: 1,
        compacted_count: 1,
    }));
    parent
}

fn assert_config_and_boundaries(parent: &Session, child: &Session) {
    let source = serde_json::to_value(parent).unwrap();
    let result = serde_json::to_value(child).unwrap();
    for key in [
        "system_prompt",
        "agent_profile",
        "model",
        "provider_key",
        "route_api_method",
        "reasoning_effort",
        "context_cap",
        "planning_mode",
        "account_pins",
        "account_failover",
        "subagent_model",
        "agent_model_overrides",
        "improve_mode",
        "autoreview_enabled",
        "autojudge_enabled",
        "is_canary",
        "testing_build",
        "working_dir",
        "is_debug",
    ] {
        assert_eq!(result.get(key), source.get(key), "inherited {key}");
    }
    assert_ne!(child.id, parent.id);
    assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
    assert_eq!(child.status, SessionStatus::Closed);
    assert!(child.provider_session_id.is_none());
    assert!(child.model_usage_turn_id.is_none());
    assert!(child.account_failover_home.is_empty());
    assert!(child.original_working_dir.is_none());
    assert!(child.custom_title.is_none());
    assert!(!child.saved);
    assert!(child.save_label.is_none());
    assert_eq!(child.migration_epoch, 0);
    assert!(child.env_snapshots.is_empty());
    assert!(child.memory_injections.is_empty());
    assert!(child.replay_events.is_empty());
}

#[test]
fn fork_policy_preserves_state_and_fresh_boundaries_after_reload() {
    with_home(|| {
        let parent = parent();
        let before = serde_json::to_value(&parent).unwrap();
        let mut child = parent.clone_for_fork();
        child.save().unwrap();
        let mut child = Session::load(&child.id).unwrap();
        assert_config_and_boundaries(&parent, &child);
        assert_eq!(child.compaction, parent.compaction);
        assert_eq!(child.messages.len(), parent.messages.len() + 1);
        assert_eq!(child.messages[0].id, parent.messages[0].id);
        assert_eq!(
            serde_json::to_value(&child.messages[0].content).unwrap(),
            serde_json::to_value(&parent.messages[0].content).unwrap()
        );
        assert_eq!(
            child.messages.last().unwrap().display_role,
            Some(super::super::StoredDisplayRole::System)
        );
        Arc::make_mut(child.compaction.as_mut().unwrap()).summary_text = "child summary".into();
        assert_eq!(
            parent.compaction.as_ref().unwrap().summary_text,
            "source summary"
        );
        assert_eq!(serde_json::to_value(&parent).unwrap(), before);
    });
}

#[test]
fn handoff_policy_uses_supplied_summary_and_no_source_history() {
    with_home(|| {
        let parent = parent();
        for summary in [
            None,
            Some(Arc::new(StoredCompactionState {
                summary_text: "handoff summary".into(),
                openai_encrypted_content: None,
                covers_up_to_turn: 1,
                original_turn_count: 1,
                compacted_count: 0,
            })),
        ] {
            let mut child = parent.create_handoff_child(summary.clone());
            child.save().unwrap();
            let child = Session::load(&child.id).unwrap();
            assert_config_and_boundaries(&parent, &child);
            assert!(child.messages.is_empty());
            assert_eq!(child.compaction, summary);
        }
    });
}

#[test]
fn fork_policy_uses_latest_worker_sidecar_including_explicit_clear() {
    with_home(|| {
        let mut parent = parent();
        parent.save().unwrap();
        let stale = Session::load(&parent.id).unwrap();
        parent
            .set_agent_model_override("review", Some("new-review-model".into()))
            .unwrap();
        assert_eq!(
            stale.clone_for_fork().agent_model_overrides["review"],
            "new-review-model"
        );
        parent.set_agent_model_override("review", None).unwrap();
        assert!(stale.clone_for_fork().agent_model_overrides.is_empty());
    });
}
