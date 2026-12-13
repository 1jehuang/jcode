//! Agent-side endpoint. Never construct a host provider from client settings.
use super::*;

#[derive(Clone)]
pub(super) struct WorkerInference {
    session: String,
    binding: String,
    client_env: String,
    owns_loop: bool,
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
        let client_env = context
            .submitting_client_env
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Missing submitting worker"))?;
        uuid::Uuid::parse_str(client_env)?;
        let model = context
            .route
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Missing worker model"))?
            .model
            .clone();
        Ok(Arc::new(Self {
            session: session.into(),
            binding: binding.into(),
            client_env: client_env.into(),
            owns_loop: context.worker_owns_loop,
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
        remote_exec::infer(
            &self.session,
            &self.client_env,
            &self.binding,
            messages,
            tools,
            system,
        )
        .await
    }
    fn supports_compaction(&self) -> bool {
        // An agent-style worker manages its own conversation. Raw inference
        // workers rely on the gateway to keep the native history in budget.
        !self.owns_loop
    }
    fn owns_agent_loop(&self) -> bool {
        self.owns_loop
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
