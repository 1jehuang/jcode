//! The gateway owns the agent loop. The submitting worker owns the configured
//! provider, including desktop-only transports, keys and private endpoints.
use super::*;
use crate::message::StreamEvent;
use crate::provider::Provider;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::watch;

struct ActiveBinding {
    session: String,
    provider: Weak<dyn Provider>,
    model: watch::Sender<String>,
    call: u64,
}

static ACTIVE: LazyLock<Mutex<HashMap<String, ActiveBinding>>> = LazyLock::new(Default::default);

/// Single-turn capability, never a provider name or a credential lookup.
pub(super) struct Binding(pub String);
impl Binding {
    pub fn new(session: &str, provider: &Arc<dyn Provider>, model: watch::Sender<String>) -> Self {
        let key = uuid::Uuid::new_v4().to_string();
        let binding = ActiveBinding {
            session: session.into(),
            provider: Arc::downgrade(provider),
            model,
            call: 0,
        };
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), binding);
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

pub(crate) fn bound_inference_provider(
    binding: &str,
    session: &str,
    coordinator: bool,
) -> Result<(Arc<dyn Provider>, impl Fn(&Result<StreamEvent>) + use<>)> {
    let mut bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (provider, active) = bindings
        .get_mut(binding)
        .filter(|b| b.session == session)
        .and_then(|b| Some((b.provider.upgrade()?, b)))
        .context("No active provider for this worker inference request")?;
    // A fork uses this same capability. It must neither publish a model nor
    // invalidate the coordinator's observer. A later root RPC supersedes it.
    let observer = coordinator.then(|| {
        active.call = active.call.wrapping_add(1);
        (binding.to_owned(), active.call)
    });
    let observe = move |item: &Result<StreamEvent>| {
        if let Some((key, call)) = &observer
            && let Ok(StreamEvent::ResolvedModel { model }) = item
            && jcode_serverless::gateway::valid_served_model(model)
            && let Some(active) = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).get(key)
            && active.call == *call
        {
            let _ = active.model.send(model.clone());
        }
    };
    Ok((provider, observe))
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
