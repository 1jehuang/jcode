use super::*;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone)]
struct ResetProbe {
    label: &'static str,
    owner: Weak<MultiProvider>,
    calls: Arc<AtomicUsize>,
    fail: Arc<AtomicBool>,
}

#[async_trait]
impl Provider for ResetProbe {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("reset fixture must not run inference")
    }

    async fn reset_conversation_state(&self) -> Result<()> {
        let owner = self.owner.upgrade().unwrap();
        assert!(
            owner.openai.try_write().is_ok(),
            "slot lock held during reset"
        );
        assert!(
            owner.openai_compatible_profiles.try_write().is_ok(),
            "profile lock held during reset"
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        anyhow::ensure!(
            !self.fail.load(Ordering::SeqCst),
            "{} reset failed",
            self.label
        );
        Ok(())
    }

    fn name(&self) -> &str {
        self.label
    }

    fn model(&self) -> String {
        format!("{}-configured-model", self.label)
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

fn probe(owner: &Arc<MultiProvider>, label: &'static str) -> Arc<ResetProbe> {
    Arc::new(ResetProbe {
        label,
        owner: Arc::downgrade(owner),
        calls: Arc::new(AtomicUsize::new(0)),
        fail: Arc::new(AtomicBool::new(false)),
    })
}

#[test]
fn reset_visits_active_inactive_and_existing_profiles_without_creating_slots() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _trust = TrustOverride::clear();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let provider = Arc::new(MultiProvider::new_fast());
        let active = probe(&provider, "active");
        let inactive = probe(&provider, "inactive");
        let profile = probe(&provider, "profile");
        *provider.openai.write().unwrap() = Some(active.clone());
        *provider.anthropic.write().unwrap() = Some(inactive.clone());
        provider
            .openai_compatible_profiles
            .write()
            .unwrap()
            .insert("existing".into(), profile.clone());
        *provider.active.write().unwrap() = ActiveProvider::OpenAI;
        let model = provider.model();
        let empty_before = [
            provider.copilot_api.read().unwrap().is_none(),
            provider.antigravity.read().unwrap().is_none(),
            provider.gemini.read().unwrap().is_none(),
            provider.cursor.read().unwrap().is_none(),
            provider.openrouter.read().unwrap().is_none(),
            provider.bedrock.read().unwrap().is_none(),
        ];
        assert!(empty_before.into_iter().all(|empty| empty));

        provider.reset_conversation_state().await.unwrap();

        for runtime in [active, inactive, profile] {
            assert_eq!(runtime.calls.load(Ordering::SeqCst), 1, "{}", runtime.label);
        }
        assert_eq!(provider.model(), model);
        assert_eq!(provider.active_provider(), ActiveProvider::OpenAI);
        assert_eq!(provider.openai_compatible_profiles.read().unwrap().len(), 1);
        assert!(provider.copilot_api.read().unwrap().is_none());
        assert!(provider.antigravity.read().unwrap().is_none());
        assert!(provider.gemini.read().unwrap().is_none());
        assert!(provider.cursor.read().unwrap().is_none());
        assert!(provider.openrouter.read().unwrap().is_none());
        assert!(provider.bedrock.read().unwrap().is_none());
    });
}

#[test]
fn reset_attempts_every_existing_runtime_and_aggregates_failures() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _trust = TrustOverride::clear();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let provider = Arc::new(MultiProvider::new_fast());
        let first = probe(&provider, "first");
        let last = probe(&provider, "last");
        let successful = probe(&provider, "successful");
        first.fail.store(true, Ordering::SeqCst);
        last.fail.store(true, Ordering::SeqCst);
        *provider.anthropic.write().unwrap() = Some(first.clone());
        *provider.openai.write().unwrap() = Some(successful.clone());
        provider
            .openai_compatible_profiles
            .write()
            .unwrap()
            .insert("last".into(), last.clone());
        let error = provider.reset_conversation_state().await.unwrap_err();
        assert!(
            error.to_string().contains("first reset failed"),
            "{error:#}"
        );
        assert!(error.to_string().contains("last reset failed"), "{error:#}");
        for runtime in [&first, &last, &successful] {
            assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
        }
        first.fail.store(false, Ordering::SeqCst);
        last.fail.store(false, Ordering::SeqCst);
        provider.reset_conversation_state().await.unwrap();
        for runtime in [first, last, successful] {
            assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
        }
    });
}
