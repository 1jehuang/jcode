use crate::agent::Agent;
use crate::bus::{Bus, BusEvent};
use crate::message::{Message, ToolDefinition};
use crate::provider::{EventStream, ModelRoute, Provider};
use crate::tool::Registry;
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Clone)]
struct SharedCatalog(Arc<AtomicUsize>);

#[async_trait]
impl Provider for SharedCatalog {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("not used")
    }

    fn name(&self) -> &str {
        "reattach-catalog"
    }

    fn model(&self) -> String {
        "configured-model".into()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn prefetch_models(&self) -> Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn available_models_display(&self) -> Vec<String> {
        let mut models = vec![self.model()];
        if self.0.load(Ordering::SeqCst) != 0 {
            models.push("discovered-model".into());
        }
        models
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        if self.0.load(Ordering::SeqCst) == 0 {
            return Vec::new();
        }
        vec![ModelRoute {
            model: "discovered-model".into(),
            provider: self.name().into(),
            api_method: "openai-compatible".into(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        }]
    }
}

#[test]
fn a_late_attach_receives_cached_routes_without_another_prefetch() {
    let _guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let calls = Arc::new(AtomicUsize::new(0));
            let provider: Arc<dyn Provider> = Arc::new(SharedCatalog(calls.clone()));
            for _ in 0..2 {
                let agent = Arc::new(Mutex::new(Agent::new(provider.clone(), Registry::empty())));
                // The second subscriber missed the first attach's completed discovery.
                let mut events = Bus::global().subscribe();
                super::spawn_model_prefetch_update(provider.clone(), agent.clone());
                tokio::time::timeout(Duration::from_secs(2), async {
                    while !matches!(events.recv().await.unwrap(), BusEvent::ModelsUpdated) {}
                })
                .await
                .expect("each client needs a model update");
                let event =
                    crate::server::provider_control::available_models_updated_event(&agent).await;
                let crate::protocol::ServerEvent::AvailableModelsUpdated {
                    available_model_routes,
                    ..
                } = event
                else {
                    panic!("missing model catalog");
                };
                assert!(
                    available_model_routes
                        .iter()
                        .any(|route| route.model == "discovered-model")
                );
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            }
        });
}
