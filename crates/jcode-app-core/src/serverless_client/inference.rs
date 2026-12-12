//! The gateway owns the agent loop. The submitting worker owns the configured
//! provider, including desktop-only transports, keys and private endpoints.
use super::*;
use crate::provider::Provider;
use std::sync::{Arc, LazyLock, Mutex, Weak};

static ACTIVE: LazyLock<Mutex<HashMap<String, Weak<dyn Provider>>>> =
    LazyLock::new(Default::default);

/// Single-turn capability, never a provider name or a credential lookup.
pub(super) struct Binding(pub String);
impl Binding {
    pub fn new(provider: &Arc<dyn Provider>) -> Self {
        let key = uuid::Uuid::new_v4().to_string();
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), Arc::downgrade(provider));
        Self(key)
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(crate) fn bound_inference_provider(binding: &str) -> Result<Arc<dyn Provider>> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(binding)
        .and_then(Weak::upgrade)
        .context("No active provider for this worker inference request")
}

impl ServerlessGatewayProvider {
    pub fn from_env_with_inference(local: Arc<dyn Provider>) -> Result<Self> {
        anyhow::ensure!(
            !local.owns_agent_loop(),
            "Expected a local inference provider, not another agent loop"
        );
        let mut gateway = Self::from_env()?;
        gateway.inference = Some(local);
        Ok(gateway)
    }
}

pub(super) fn bootstrap_provider<'a>(
    requested: &'a str,
    credentials: &HashMap<String, String>,
) -> &'a str {
    match requested {
        "" | "auto" => {
            if credentials.contains_key("anthropic") {
                "anthropic"
            } else if credentials.contains_key("openai") {
                "openai"
            } else {
                "worker"
            }
        }
        "claude" | "anthropic" | "anthropic-api" => "anthropic",
        "openai" | "openai-api" => "openai",
        _ => "worker",
    }
}
