//! The gateway owns the agent loop. The submitting worker owns the configured
//! provider, including desktop-only transports, keys and private endpoints.
use super::*;
use crate::provider::Provider;
use std::sync::{Arc, LazyLock, Mutex, Weak};

type ActiveBindings = HashMap<String, (String, Weak<dyn Provider>)>;

static ACTIVE: LazyLock<Mutex<ActiveBindings>> = LazyLock::new(Default::default);

/// Single-turn capability, never a provider name or a credential lookup.
pub(super) struct Binding(pub String);
impl Binding {
    pub fn new(session: &str, provider: &Arc<dyn Provider>) -> Self {
        let key = uuid::Uuid::new_v4().to_string();
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), (session.into(), Arc::downgrade(provider)));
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

pub(crate) fn bound_inference_provider(binding: &str, session: &str) -> Result<Arc<dyn Provider>> {
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(binding)
        .filter(|(owner, _)| owner == session)
        .and_then(|(_, provider)| provider.upgrade())
        .context("No active provider for this worker inference request")
}

impl ServerlessGatewayProvider {
    pub fn from_env_with_inference(local: Arc<dyn Provider>) -> Result<Self> {
        anyhow::ensure!(
            local.name() != "serverless",
            "Cannot delegate serverless inference to itself"
        );
        let mut gateway = Self::from_env()?;
        gateway.inference = Some(local);
        Ok(gateway)
    }
}

pub(super) fn bootstrap_provider(
    requested: &str,
    credentials: &HashMap<String, String>,
) -> &'static str {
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

#[cfg(test)]
#[path = "worker_callback_tests.rs"]
mod callback_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_vault_slots_do_not_select_anthropic() {
        let mut credentials = HashMap::from([("gemini".into(), "key".into())]);
        assert_eq!(bootstrap_provider("auto", &credentials), "worker");
        credentials.insert("gemini#2".into(), "second".into());
        assert_eq!(bootstrap_provider("auto", &credentials), "worker");
        credentials.insert("openai".into(), "native".into());
        assert_eq!(bootstrap_provider("auto", &credentials), "openai");
        for requested in [
            "gemini",
            "gemini-api",
            "ollama",
            "openrouter",
            "bedrock",
            "copilot",
            "antigravity",
        ] {
            assert_eq!(bootstrap_provider(requested, &credentials), "worker");
        }
    }
}
