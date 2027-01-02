use super::*;
use jcode_serverless::gateway::ToolScope;

/// Host-privileged tools that must never be exposed to multi-tenant serverless sessions.
pub const SERVERLESS_BLOCKED_TOOLS: &[&str] = &["selfdev", "desktop_selfdev", "debug_socket"];

/// No host-privileged tools or ambient session search. Only the authenticated
/// root turn can add a search capability, not a worker or an unbound registry.
pub async fn serverless_registry(provider: Arc<dyn Provider>) -> Registry {
    registry(provider, None).await
}

/// Restore from the request on every leg, never from the session or transcript.
pub(super) async fn for_turn(
    provider: Arc<dyn Provider>,
    request: &TurnRequest,
) -> Result<Registry> {
    let scope = request.context.as_ref().and_then(|c| c.tool_scope.clone());
    anyhow::ensure!(
        scope.is_none() || !provider.owns_agent_loop(),
        "Serverless tool restrictions require a provider that runs tools through Jcode"
    );
    Ok(registry(provider, scope.map(Arc::new)).await)
}

pub(super) async fn registry(
    provider: Arc<dyn Provider>,
    scope: Option<Arc<ToolScope>>,
) -> Registry {
    let registry = Registry::new_with_turn_scope(provider, scope).await;
    // Never use the gateway process's own feedback identity for tenant sessions.
    registry.unregister("maintainer_feedback").await;
    for tool in SERVERLESS_BLOCKED_TOOLS {
        registry.unregister(tool).await;
    }
    registry
        .register(
            "env".to_string(),
            Arc::new(crate::tool::env::EnvTool::new()),
        )
        .await;
    registry
}
