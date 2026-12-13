use super::*;

#[cfg(unix)]
#[tokio::test]
async fn coordinator_calls_of_a_swarm_message_are_not_person_prompts() {
    use crate::agent::Agent;
    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::{EventStream, Provider};
    use crate::tool::Registry;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Clone)]
    struct DoneProvider;

    #[async_trait::async_trait]
    impl Provider for DoneProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamEvent::TextDelta("done".into())),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".into()),
                }),
            ])))
        }
        fn name(&self) -> &str {
            "swarm-message-hook-test"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    let _guard = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let log = home.path().join("prompts.log");
    let hook = home.path().join("hook.sh");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ncat >> {0}\necho >> {0}\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let previous_home = std::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_HOOK_USER_PROMPT_SUBMIT", &hook);
    crate::config::invalidate_config_cache();

    let provider: Arc<dyn Provider> = Arc::new(DoneProvider);
    let agent = Agent::new_with_session(
        provider,
        Registry::empty(),
        crate::session::Session::create(None, None),
        None,
    );
    let agent = Arc::new(tokio::sync::Mutex::new(agent));
    let result = run_swarm_message(agent, "fix the build").await;

    crate::env::remove_var("JCODE_HOOK_USER_PROMPT_SUBMIT");
    match previous_home {
        Some(value) => crate::env::set_var("JCODE_HOME", value),
        None => crate::env::remove_var("JCODE_HOME"),
    }
    crate::config::invalidate_config_cache();
    result.unwrap();

    let recorded = std::fs::read_to_string(&log).unwrap();
    let origins: Vec<serde_json::Value> = recorded
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["origin"].clone())
        .collect();
    // Planner, one worker, and the integration prompt.
    assert_eq!(origins.len(), 3, "{recorded}");
    assert!(
        origins.iter().all(|origin| origin["kind"] == "host"),
        "{origins:?}"
    );
}
