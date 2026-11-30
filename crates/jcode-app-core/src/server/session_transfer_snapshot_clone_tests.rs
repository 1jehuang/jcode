//! Persisted-state regression for both daemon child consumers.
//! Inbound tree: session_transfer_snapshot tests -> split and transfer constructors.
//! Outbound tree: isolated storage -> saved parent -> child save/load -> state assertions.
use super::*;

#[test]
fn daemon_children_preserve_full_configuration_and_reset_source_ownership() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let previous = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    let result = std::panic::catch_unwind(|| {
        let mut parent = Session::create(None, None);
        parent.model = Some("future-model".into());
        parent.provider_key = Some("custom-provider".into());
        parent.route_api_method = Some("openai-compatible:custom-provider".into());
        parent.reasoning_effort = Some("high".into());
        parent.context_cap = Some(32000);
        parent.account_pins.insert(
            "openai".into(),
            crate::session::AccountPin::new("account-a", Some("identity-a".into())),
        );
        parent.account_failover = Some(false);
        parent.account_failover_home = parent.account_pins.clone();
        parent
            .agent_model_overrides
            .insert("review".into(), "inherit".into());
        parent.subagent_model = Some("worker-model".into());
        parent.provider_session_id = Some("source-upstream".into());
        parent.model_usage_turn_id = Some("source-turn".into());
        parent.add_message(
            crate::message::Role::User,
            vec![crate::message::ContentBlock::Text {
                text: "daemon history".into(),
                cache_control: None,
            }],
        );
        parent.save().unwrap();
        let mut unsaved = parent.clone();
        unsaved.reasoning_effort = Some("low".into());
        unsaved.context_cap = Some(1000);
        let (fork_id, _) = clone_split_session(&parent.id, Some(&unsaved)).unwrap();
        let (transfer_id, _) = create_transfer_child_session(&parent.id, &parent, None).unwrap();
        for id in [&fork_id, &transfer_id] {
            let child = Session::load(id).unwrap();
            let source = serde_json::to_value(&parent).unwrap();
            let result = serde_json::to_value(&child).unwrap();
            for key in [
                "model",
                "provider_key",
                "route_api_method",
                "reasoning_effort",
                "context_cap",
                "account_pins",
                "account_failover",
                "agent_model_overrides",
                "subagent_model",
            ] {
                assert_eq!(result.get(key), source.get(key), "daemon inherited {key}");
            }
            assert_ne!(child.id, parent.id);
            assert_eq!(child.parent_id.as_deref(), Some(parent.id.as_str()));
            assert!(child.provider_session_id.is_none());
            assert!(child.model_usage_turn_id.is_none());
            assert!(child.account_failover_home.is_empty());
            if id == &fork_id {
                assert_eq!(child.messages[0].id, parent.messages[0].id);
                assert_eq!(child.messages.len(), parent.messages.len() + 1);
            } else {
                assert!(child.messages.is_empty());
                assert!(child.compaction.is_none());
            }
            crate::session_env::remove_session_env(id);
        }
    });
    match previous {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
