//! The gateway owns the agent loop. The submitting worker owns the configured
//! provider, including desktop-only transports, keys and private endpoints.
use super::*;
use crate::message::StreamEvent;
use crate::provider::Provider;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::watch;

/// One replaceable snapshot. A model refinement can arrive before the client
/// polls the accepted request, and must not overwrite its access method.
#[derive(Clone, Debug, Default)]
pub(super) struct WorkerRoute {
    pub call: u64,
    pub accepted: Option<(String, jcode_provider_core::ServingAuth)>,
    pub resolved: Option<String>,
    pub upstream: Option<String>,
}

struct ActiveBinding {
    session: String,
    provider: Weak<dyn Provider>,
    route: watch::Sender<WorkerRoute>,
    call: u64,
}

static ACTIVE: LazyLock<Mutex<HashMap<String, ActiveBinding>>> = LazyLock::new(Default::default);

/// Single-turn capability, never a provider name or a credential lookup.
pub(super) struct Binding(pub String);
impl Binding {
    pub fn new(
        session: &str,
        provider: &Arc<dyn Provider>,
        route: watch::Sender<WorkerRoute>,
    ) -> Self {
        let key = uuid::Uuid::new_v4().to_string();
        let binding = ActiveBinding {
            session: session.into(),
            provider: Arc::downgrade(provider),
            route,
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

type BoundInference<Observer> = (Arc<dyn Provider>, Observer);

pub(crate) fn bound_inference_provider(
    binding: &str,
    session: &str,
    coordinator: bool,
) -> Result<BoundInference<impl Fn(&Result<StreamEvent>) + use<>>> {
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
        let (Some((key, call)), Ok(event)) = (&observer, item) else {
            return;
        };
        match event {
            StreamEvent::ServingRoute { model, .. } | StreamEvent::ResolvedModel { model }
                if jcode_serverless::gateway::valid_served_model(model) => {}
            StreamEvent::UpstreamProvider { provider }
                if !provider.trim().is_empty()
                    && provider.len() <= 96
                    && !provider.chars().any(char::is_control) => {}
            _ => return,
        }
        let bindings = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = bindings.get(key).filter(|a| a.call == *call) else {
            return;
        };
        active.route.send_modify(|route| {
            if route.call != *call || matches!(event, StreamEvent::ServingRoute { .. }) {
                *route = WorkerRoute {
                    call: *call,
                    ..Default::default()
                };
            }
            match event {
                StreamEvent::ServingRoute { model, auth_method } => {
                    route.accepted = Some((model.clone(), *auth_method))
                }
                StreamEvent::ResolvedModel { model } => route.resolved = Some(model.clone()),
                StreamEvent::UpstreamProvider { provider } => {
                    route.upstream = Some(provider.clone())
                }
                _ => unreachable!(),
            }
        });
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
