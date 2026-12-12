//! Agent-side endpoint. Never construct a host provider from client settings.
use super::*;

#[derive(Clone)]
pub(super) struct WorkerInference {
    session: String,
    binding: String,
    model: String,
}

impl WorkerInference {
    pub fn for_turn(session: &str, request: &TurnRequest) -> Result<Arc<dyn Provider>> {
        let context = request
            .context
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker inference context"))?;
        let binding = context
            .inference_binding
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker inference binding"))?;
        uuid::Uuid::parse_str(binding)?;
        let model = context
            .route
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker model"))?
            .model
            .clone();
        Ok(Arc::new(Self {
            session: session.into(),
            binding: binding.into(),
            model,
        }))
    }
}

#[async_trait::async_trait]
impl Provider for WorkerInference {
    async fn complete(
        &self,
        messages: &[crate::message::Message],
        tools: &[crate::message::ToolDefinition],
        system: &str,
        _: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        remote_exec::infer(&self.session, &self.binding, messages, tools, system).await
    }
    fn name(&self) -> &str {
        "worker"
    }
    fn model(&self) -> String {
        self.model.clone()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}
