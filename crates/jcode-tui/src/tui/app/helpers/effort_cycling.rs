pub(in crate::tui::app) fn effort_bar(index: usize, total: usize) -> String {
    let mut bar = String::new();
    for i in 0..total {
        if i == index {
            bar.push('●');
        } else {
            bar.push('○');
        }
    }
    bar
}

#[cfg(test)]
mod tests {
    use crate::provider::Provider;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct EffortProvider {
        effort: Arc<Mutex<Option<String>>>,
        levels: &'static [&'static str],
    }

    #[async_trait::async_trait]
    impl Provider for EffortProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            unreachable!("effort checks never run inference")
        }
        fn name(&self) -> &str {
            "effort-test"
        }
        fn model(&self) -> String {
            "future-effort-model".into()
        }
        fn reasoning_effort(&self) -> Option<String> {
            self.effort.lock().unwrap().clone()
        }
        fn available_efforts(&self) -> Vec<&'static str> {
            self.levels.to_vec()
        }
        fn set_reasoning_effort(&self, effort: &str) -> anyhow::Result<()> {
            *self.effort.lock().unwrap() = (effort != "default").then(|| effort.to_owned());
            Ok(())
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    #[test]
    fn r26_local_effort_cycle_preserves_default_and_wrap_intent() {
        let _guard = crate::storage::lock_test_env();
        let levels = jcode_provider_core::OPENAI_SELECTABLE_EFFORTS;
        for (current, direction, expected) in [
            (None, 1, "max"),
            (None, -1, "xhigh"),
            (Some("unknown"), 1, "max"),
            (Some("unknown"), -1, "xhigh"),
            (Some("none"), -1, "max"),
            (Some("max"), 1, "swarm"),
            (Some("swarm"), 1, "none"),
            (Some("swarm"), -1, "max"),
            (Some("low"), 1, "medium"),
            (Some("high"), -1, "medium"),
        ] {
            let mut app = crate::tui::app::tests::create_test_app();
            let provider = EffortProvider {
                effort: Arc::new(Mutex::new(current.map(str::to_owned))),
                levels,
            };
            app.provider = Arc::new(provider.clone());
            app.cycle_effort(direction);
            assert_eq!(
                provider.reasoning_effort().as_deref(),
                Some(expected),
                "{current:?} direction {direction}"
            );
        }
        for levels in [&[][..], &["swarm"][..]] {
            let mut app = crate::tui::app::tests::create_test_app();
            let provider = EffortProvider {
                effort: Arc::new(Mutex::new(None)),
                levels,
            };
            app.provider = Arc::new(provider.clone());
            app.cycle_effort(1);
            assert_eq!(
                provider.reasoning_effort(),
                None,
                "no ordinary rung must not activate orchestration"
            );
        }
    }

    #[test]
    fn r26_default_effort_bar_uses_highest_reasoning_rung() {
        let _guard = crate::storage::lock_test_env();
        let mut app = crate::tui::app::tests::create_test_app();
        app.provider = Arc::new(EffortProvider {
            effort: Arc::new(Mutex::new(Some("low".into()))),
            levels: jcode_provider_core::OPENAI_SELECTABLE_EFFORTS,
        });
        assert!(crate::tui::app::model_context::handle_model_command(
            &mut app,
            "/effort default"
        ));
        assert_eq!(app.provider.reasoning_effort(), None);
        assert_eq!(
            app.status_notice.as_ref().map(|(text, _)| text.as_str()),
            Some("Effort: default ○○○○○○●○")
        );
    }
}
