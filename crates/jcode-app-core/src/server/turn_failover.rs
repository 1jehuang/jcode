//! Server-side account router for clients that cannot run the TUI's
//! client-side countdown (Jcode Desktop and SDK clients via the harness API).
//!
//! The TUI catches a usage/rate-limit failure, picks the next pool-approved
//! route with the shared ranking, and resends after a cancellable countdown.
//! API clients only ever saw the raw error card. When a client opts in with
//! `supports_server_failover`, the server performs the same switch itself and
//! re-runs the failed turn on the new route, without duplicating the user
//! message. The same pool rules apply: the source must be in the auto-switch
//! pool, the target must be pool-approved, and `cross_provider_failover` must
//! be in countdown (automatic) mode.

use crate::agent::Agent;
use crate::protocol::ServerEvent;
use crate::provider::RouteSelection;
use jcode_provider_core::{ResolvedCredential, route_pool_key, route_pool_key_for_provider};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

/// Distinct accounts to try after the first failure before giving up.
const MAX_SERVER_FAILOVERS: usize = 3;

/// Whether `error` is the kind of failure the account router should handle.
pub(super) fn error_wants_failover(error: &str) -> bool {
    if crate::network_retry::hosted_turn_stop(error).is_some()
        || crate::network_retry::is_cyber_policy_error(error)
    {
        return false;
    }
    if crate::provider::parse_failover_prompt_message(error).is_some() {
        return true;
    }
    jcode_provider_core::classify_failover_error_message(error).should_try_another_account()
}

/// One planned switch: how to apply it and how to describe it.
pub(super) struct FailoverTarget {
    pub selection: Option<RouteSelection>,
    pub spec: String,
    pub label: String,
}

fn describe_route(route: &crate::provider::ModelRoute) -> String {
    let method = crate::provider::ModelRouteApiMethod::parse(&route.api_method).display_label();
    format!("{} via {} ({})", route.model, method, route.provider)
}

/// Respect same-provider consent for native accounts and the relay's
/// additional vault pin. Cross-provider offers require separate consent.
pub(super) fn relay_target_allowed(agent: &Agent, spec: &str) -> bool {
    use crate::auth::account_pool::failover_provider_family as family;
    let same_provider_enabled = || {
        crate::config::Config::load()
            .provider
            .same_provider_account_failover
    };
    let provider = agent.provider_handle();
    if provider.name() != "serverless" {
        // Native sessions may have no route or a stale method after a switch.
        return family(provider.name()).is_none_or(|source| family(spec) != Some(source))
            || same_provider_enabled();
    }
    let Some(method) = agent.session_route_api_method() else {
        return false;
    };
    let (Some(source), Some(target)) = (family(&method), family(spec)) else {
        return false;
    };
    if target != source {
        return true;
    }
    // Never rotate back to the same billing identity, even if a stale
    // catalog or an older client presents it under another display label.
    if let Some(current) = route_pool_key(&method)
        && target_pool_key(spec, None).as_ref() == Some(&current)
    {
        return false;
    }
    // Legacy configured defaults specified OAuth but not a particular login.
    // Allow an approved sibling, not a change to metered credentials. An
    // explicitly named account still requires its own automatic policy.
    let unnamed_subscription = matches!(method.as_str(), "openai-oauth" | "claude-oauth")
        && provider.oauth_account_label().is_none()
        && spec
            .split_once(':')
            .is_some_and(|(target, _)| jcode_provider_core::oauth_account_label(target).is_some());
    (provider.automatic_account_failover() || unnamed_subscription) && same_provider_enabled()
}

fn automatic_target_allowed(agent: &Agent, spec: &str) -> bool {
    relay_target_allowed(agent, spec)
        && crate::provider::MultiProvider::is_failover_route_pool_approved(spec)
}

pub(super) fn automatic_switch_denial(agent: &Agent, spec: &str) -> Option<&'static str> {
    jcode_provider_core::AutomaticFailoverEligibility {
        automatic_consent: crate::config::Config::load()
            .provider
            .cross_provider_failover
            == crate::config::CrossProviderFailoverMode::Countdown,
        source_pool_member: super::provider_control::automatic_failover_source_is_pool_member(
            agent,
        ),
        target_pool_approved: automatic_target_allowed(agent, spec),
    }
    .denial_reason()
}

/// Match the billing identity checked by the source consent gate. Native
/// sessions can start without a route, but a relay's unnamed default must
/// never be inferred from this machine's active login.
fn failover_source_key(agent: &Agent, method: &str) -> Option<String> {
    let provider = agent.provider_handle();
    let name = provider.name().to_ascii_lowercase();
    let route_key = route_pool_key_for_provider(method, &agent.provider_name());
    match (name.as_str(), provider.active_resolved_credential()) {
        // A native model switch can leave an old session method behind.
        // The live credential, not the saved method, backs this request.
        ("openai", Some(ResolvedCredential::ApiKey)) => Some("openai-api".into()),
        ("claude" | "anthropic", Some(ResolvedCredential::ApiKey)) => Some("anthropic-api".into()),
        _ if route_key.is_some() => route_key,
        ("openai", Some(ResolvedCredential::Oauth)) => provider
            .oauth_account_label()
            .or_else(crate::auth::codex::active_account_label)
            .map(|label| format!("openai:{label}")),
        ("claude" | "anthropic", Some(ResolvedCredential::Oauth)) => provider
            .oauth_account_label()
            .or_else(crate::auth::claude::active_account_label)
            .map(|label| format!("claude:{label}")),
        ("serverless", _) => {
            let family = jcode_provider_core::AuthRoute::parse(method)?
                .provider
                .bare_model_prefix();
            Some(format!("{family}:{}", provider.oauth_account_label()?))
        }
        _ => Some(name),
    }
}

/// A catalog selection retains provider-specific methods (e.g. Antigravity
/// ACP and compatible profiles). An off-catalog prompt only has its spec.
fn target_pool_key(spec: &str, selection: Option<&RouteSelection>) -> Option<String> {
    selection
        .and_then(|route| match route.runtime_key {
            // Legacy catalog methods such as `api-key` and `openai-key`
            // resolve to the same metered keys as today's routed specs.
            jcode_provider_core::RuntimeKey::AnthropicApiKey
            | jcode_provider_core::RuntimeKey::OpenAIApiKey => {
                route_pool_key(&route.runtime_key.stable_id())
            }
            _ => route_pool_key_for_provider(&route.api_method, &route.provider_label),
        })
        .or_else(|| route_pool_key(spec.split_once(':')?.0))
}

/// Remember the failed account and pick the next pool-approved route, or
/// `None` when automatic switching is disabled or nothing eligible remains.
pub(super) fn pick_failover_target(
    agent: &Agent,
    error: &str,
    attempted_accounts: &mut HashSet<String>,
) -> Option<FailoverTarget> {
    if crate::config::Config::load()
        .provider
        .cross_provider_failover
        != crate::config::CrossProviderFailoverMode::Countdown
    {
        return None;
    }
    if !error_wants_failover(error) {
        return None;
    }
    if !super::provider_control::automatic_failover_source_is_pool_member(agent) {
        return None;
    }
    let current_api_method = agent.session_route_api_method().unwrap_or_default();
    attempted_accounts.extend(failover_source_key(agent, &current_api_method));
    let eligible = |spec: &str, selection: Option<&RouteSelection>| {
        target_pool_key(spec, selection).is_none_or(|key| !attempted_accounts.contains(&key))
            && automatic_target_allowed(agent, spec)
    };
    let routes = agent.model_routes();
    let route_for_spec = |spec: &str| {
        routes
            .iter()
            .filter(|route| route.available)
            .find(|route| RouteSelection::from_model_route(route).routed_model_spec() == spec)
    };

    // A provider prompt can name an account tried earlier in this turn,
    // even if that exact model is absent from the catalog. Fall through to
    // shared ranking in that case rather than dropping a fresh backup.
    if let Some(prompt) = crate::provider::parse_failover_prompt_message(error)
        && let Some(spec) = prompt.target_route.as_deref()
    {
        let route = route_for_spec(spec);
        let selection = route.map(RouteSelection::from_model_route);
        if eligible(spec, selection.as_ref()) {
            return Some(FailoverTarget {
                selection,
                spec: spec.to_string(),
                label: route.map(describe_route).unwrap_or(prompt.to_label),
            });
        }
    }

    // Otherwise use the same shared ranking the TUI uses.
    let pool = crate::auth::account_pool::AccountPool::load();
    let ranked = jcode_provider_core::rank_fallback_routes(
        &routes,
        &agent.provider_model(),
        &agent.provider_name(),
        &current_api_method,
        crate::provider::FallbackPickOptions {
            credential_failure: true,
        },
        &pool.ordered_route_members(&routes),
    );
    ranked.into_iter().find_map(|index| {
        let route = &routes[index];
        let selection = RouteSelection::from_model_route(route);
        let spec = selection.routed_model_spec();
        eligible(&spec, Some(&selection)).then(|| FailoverTarget {
            spec,
            selection: Some(selection),
            label: describe_route(route),
        })
    })
}

/// Both the client countdown and the daemon must recheck consent at dispatch.
/// An automatically chosen login is not a manual `/model` account pin.
pub(super) fn apply_automatic_switch(
    agent: &mut Agent,
    spec: &str,
    selection: Option<&RouteSelection>,
) -> anyhow::Result<()> {
    if let Some(reason) = automatic_switch_denial(agent, spec) {
        anyhow::bail!("Auto-switch canceled: {reason}.");
    }
    if agent.provider_handle().name() == "serverless"
        && let Some((method, _)) = spec.split_once(':')
        && jcode_provider_core::oauth_account_label(method).is_some()
    {
        return agent.set_inherited_model(spec, Some(method));
    }
    match selection {
        Some(selection) => agent.set_route_selection(selection),
        None => agent.set_model(spec),
    }
}

/// Apply `target` to the agent and tell every attached client.
pub(super) fn apply_failover_target(
    agent: &mut Agent,
    target: &FailoverTarget,
    event_tx: &mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    apply_automatic_switch(agent, &target.spec, target.selection.as_ref())?;
    agent.reset_provider_session();
    crate::telemetry::record_model_switch();
    crate::logging::event_info(
        "server_account_failover",
        vec![
            ("target", target.spec.clone()),
            ("model", agent.provider_model()),
            ("provider", agent.provider_name()),
        ],
    );
    let _ = event_tx.send(ServerEvent::ModelChanged {
        id: 0,
        model: agent.provider_model(),
        provider_name: Some(agent.provider_name()),
        provider_route_key: agent.provider_route_key(),
        context_window: Some(agent.provider_context_window() as u64),
        error: None,
        resolved_credential: agent.active_resolved_credential(),
        provider_oauth_email: super::provider_oauth_email(agent.provider_handle().as_ref()),
        provider_oauth_account_label: agent.provider_handle().serving_oauth_account_label(),
        reasoning_effort: agent.provider_reasoning_effort(),
    });
    let _ = event_tx.send(ServerEvent::ConnectionPhase {
        phase: format!("retrying on {}", target.label),
    });
    Ok(())
}

/// Run a message turn, and when enabled, transparently fail over to the next
/// pool-approved account and retry the same turn on a usage/rate-limit error.
#[cfg(test)]
pub(super) async fn process_message_with_server_failover(
    agent: Arc<Mutex<Agent>>,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    enabled: bool,
) -> anyhow::Result<()> {
    let lease = agent.lock().await.claim_server_turn()?;
    process_reserved_message_with_server_failover(
        agent,
        &lease,
        content,
        images,
        system_reminder,
        event_tx,
        enabled,
        false,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_reserved_message_with_server_failover(
    agent: Arc<Mutex<Agent>>,
    lease: &crate::agent::TurnLease,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    enabled: bool,
    reuse_input: bool,
    display_role: Option<crate::session::StoredDisplayRole>,
) -> anyhow::Result<()> {
    let mut guard = agent.lock().await;
    if reuse_input {
        let result = guard
            .continue_turn_after_failover(lease, system_reminder, event_tx.clone())
            .await;
        return super::runtime_ssh_loops::run_reserved_followups(
            &mut guard, lease, result, event_tx,
        )
        .await;
    }
    let reminder = system_reminder.clone();
    if display_role.is_none()
        && !crate::todo::is_auto_poke_message(content)
        && let Err(error) = super::runtime_ssh_loops::rearm_on_user_turn(guard.session_id())
    {
        crate::logging::warn(&format!("Could not rearm SSH loop on user turn: {error}"));
    }
    let result = super::client_lifecycle::process_reserved_message_with_role(
        &mut guard,
        lease,
        content,
        images,
        system_reminder,
        event_tx.clone(),
        display_role,
    )
    .await;
    let result = if enabled {
        retry_turn_with_server_failover(&mut guard, lease, result, reminder, event_tx.clone()).await
    } else {
        result
    };
    super::runtime_ssh_loops::run_reserved_followups(&mut guard, lease, result, event_tx).await
}

/// Server-initiated turn (swarm spawn/assign, wake, headless reload recovery)
/// on an already locked agent. No client runs a countdown for these turns, so
/// the server always applies the account router itself.
#[cfg(test)]
pub(super) async fn process_locked_message_with_server_failover(
    agent: &mut Agent,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    let lease = agent.claim_server_turn()?;
    process_reserved_locked_message_with_server_failover(
        agent,
        &lease,
        content,
        images,
        system_reminder,
        event_tx,
    )
    .await
}

pub(super) async fn process_reserved_locked_message_with_server_failover(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    agent.validate_server_turn(lease)?;
    let reminder = system_reminder.clone();
    let result = super::client_lifecycle::process_reserved_message_streaming_mpsc(
        agent,
        lease,
        content,
        images,
        system_reminder,
        event_tx.clone(),
    )
    .await;
    let result =
        retry_turn_with_server_failover(agent, lease, result, reminder, event_tx.clone()).await;
    super::runtime_ssh_loops::run_reserved_followups(agent, lease, result, event_tx).await
}

/// A server wake has no local user echo. Persist it as a context entry and
/// publish its delivery before streaming, including when receipt notifications
/// were disabled. Failover retries reuse that entry rather than publishing it
/// again.
pub(super) async fn process_reserved_locked_context_with_server_failover(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    content: &str,
    system_reminder: Option<String>,
    display_role: crate::session::StoredDisplayRole,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    agent.validate_server_turn(lease)?;
    let reminder = system_reminder.clone();
    let result = agent
        .run_reserved_streaming_mpsc(
            lease,
            content,
            Vec::new(),
            system_reminder,
            event_tx.clone(),
            Some(display_role),
        )
        .await;
    if result.is_ok() {
        crate::runtime_memory_log::emit_event(
            crate::runtime_memory_log::RuntimeMemoryLogEvent::new(
                "turn_completed",
                "message_turn_finished",
            )
            .with_session_id(agent.session_id().to_string())
            .force_attribution(),
        );
        crate::process_memory::release_retained_heap_debounced(
            "server_turn_completed",
            std::time::Duration::from_secs(30),
        );
    }
    let result =
        retry_turn_with_server_failover(agent, lease, result, reminder, event_tx.clone()).await;
    super::runtime_ssh_loops::run_reserved_followups(agent, lease, result, event_tx).await
}

/// [`process_locked_message_with_server_failover`] for callers holding an
/// `Arc<Mutex<Agent>>`.
#[cfg(test)]
pub(super) async fn process_server_initiated_message(
    agent: Arc<Mutex<Agent>>,
    content: &str,
    images: Vec<(String, String)>,
    system_reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    let mut guard = agent.lock().await;
    process_locked_message_with_server_failover(
        &mut guard,
        content,
        images,
        system_reminder,
        event_tx,
    )
    .await
}

/// Given the result of a turn attempt, switch to the next pool-approved
/// account and re-run the same turn while it keeps failing with a
/// usage/rate-limit error.
pub(super) async fn retry_turn_with_server_failover(
    agent: &mut Agent,
    lease: &crate::agent::TurnLease,
    mut result: anyhow::Result<()>,
    reminder: Option<String>,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
) -> anyhow::Result<()> {
    agent.validate_server_turn(lease)?;
    let mut attempts = 0;
    // Turn-local only: the relay may not publish local account cooldowns.
    let mut attempted_accounts = HashSet::new();
    while let Err(error) = &result {
        if attempts >= MAX_SERVER_FAILOVERS {
            break;
        }
        let message = crate::util::format_error_chain(error);
        // Only retry a turn whose last persisted message is still the
        // request (user prompt or tool results). Never re-ask after the
        // model already produced a partial reply.
        if agent.last_message_role() != Some(crate::message::Role::User) {
            break;
        }
        let Some(target) = pick_failover_target(agent, &message, &mut attempted_accounts) else {
            break;
        };
        if let Err(switch_error) = apply_failover_target(agent, &target, &event_tx) {
            crate::logging::warn(&format!(
                "Server account failover to {} failed: {switch_error}",
                target.spec
            ));
            break;
        }
        // Keep the dispatched identity even if a runtime does not expose
        // its new binding through the session route on the next failure.
        attempted_accounts.extend(target_pool_key(&target.spec, target.selection.as_ref()));
        attempts += 1;
        result = agent
            .continue_turn_after_failover(lease, reminder.clone(), event_tx.clone())
            .await;
    }
    result
}

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_limits_and_router_prompts_want_failover() {
        for marker in [
            jcode_tool_types::UnknownToolOutcome::MARKER,
            crate::network_retry::INFERENCE_NO_REPLAY,
            "hosted turn outcome unknown:",
            crate::network_retry::HOSTED_NO_REPLAY,
            crate::network_retry::HOSTED_RETRIES_EXHAUSTED,
        ] {
            assert!(!error_wants_failover(&format!(
                "{marker} HTTP 429 Too Many Requests"
            )));
        }
        assert!(error_wants_failover(
            "The usage limit has been reached (usage_limit_reached)"
        ));
        assert!(error_wants_failover("HTTP 429 Too Many Requests"));
        assert!(error_wants_failover(
            "403 Forbidden: Your account does not have access to this model"
        ));
        assert!(!error_wants_failover("413 context length exceeded"));
        assert!(!error_wants_failover(
            "OpenAI API error 403 Forbidden: Unable to verify model access right now. Please retry."
        ));
        let prompt = jcode_provider_core::ProviderFailoverPrompt {
            from_provider: "openai".into(),
            from_label: "OpenAI (a)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (b)".into(),
            target_route: Some("openai-oauth@b:gpt-6.1-sol".into()),
            reason: "usage limit".into(),
            estimated_input_chars: 0,
            estimated_input_tokens: 0,
        };
        assert!(error_wants_failover(&prompt.to_error_message()));
    }

    use crate::message::{Message, StreamEvent, ToolDefinition};
    use crate::provider::{EventStream, ModelRoute, Provider};
    use async_trait::async_trait;
    use std::sync::Mutex as StdMutex;

    /// Fails with a usage limit while on the Anthropic API key, succeeds once
    /// the route switches to the OpenAI API key.
    #[derive(Clone)]
    struct TwoAccountProvider {
        on_openai: Arc<StdMutex<bool>>,
        calls: Arc<StdMutex<Vec<(bool, usize)>>>,
    }

    #[async_trait]
    impl Provider for TwoAccountProvider {
        async fn complete(
            &self,
            messages: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            let on_openai = *self.on_openai.lock().unwrap();
            self.calls.lock().unwrap().push((on_openai, messages.len()));
            if !on_openai {
                anyhow::bail!("HTTP 429: usage_limit_reached for this account");
            }
            let events = vec![
                Ok(StreamEvent::TextDelta("answered on backup".into())),
                Ok(StreamEvent::MessageEnd { stop_reason: None }),
            ];
            Ok(Box::pin(futures::stream::iter(events)))
        }
        fn name(&self) -> &str {
            if *self.on_openai.lock().unwrap() {
                "OpenAI"
            } else {
                "Claude"
            }
        }
        fn model(&self) -> String {
            if *self.on_openai.lock().unwrap() {
                "gpt-6.1-sol".into()
            } else {
                "claude-opus-5-5".into()
            }
        }
        fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        }
        fn set_model(&self, model: &str) -> anyhow::Result<()> {
            *self.on_openai.lock().unwrap() = model.starts_with("openai-api:");
            Ok(())
        }
        fn model_routes(&self) -> Vec<ModelRoute> {
            vec![ModelRoute {
                model: "gpt-6.1-sol".into(),
                provider: "OpenAI".into(),
                api_method: "openai-api".into(),
                available: true,
                detail: String::new(),
                cheapness: None,
                usage: None,
            }]
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    #[test]
    fn prompt_cannot_reselect_an_unpinned_api_key_via_an_alias() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        // A previous native turn test can leave an in-memory cooldown.
        crate::provider::clear_provider_unavailable_for_account("anthropic-api");
        crate::auth::account_pool::AccountPool {
            members: vec!["anthropic-api".into(), "openai-api".into()],
            ..Default::default()
        }
        .save()?;
        let provider = TwoAccountProvider {
            on_openai: Arc::default(),
            calls: Arc::default(),
        };
        let alias = "claude-api:claude-opus-5-5";
        let prompt = jcode_provider_core::ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Anthropic API".into(),
            to_provider: "claude".into(),
            to_label: "Claude API".into(),
            target_route: Some(alias.into()),
            reason: "usage limit".into(),
            estimated_input_chars: 0,
            estimated_input_tokens: 0,
        };
        for saved_method in [None, Some("openai-api")] {
            let mut session = crate::session::Session::create(None, None);
            session.route_api_method = saved_method.map(str::to_owned);
            let agent = Agent::new_with_session(
                Arc::new(provider.clone()),
                crate::tool::Registry::empty(),
                session,
                None,
            );
            assert_eq!(agent.session_route_api_method().as_deref(), saved_method);
            assert!(automatic_target_allowed(&agent, alias));
            let target =
                pick_failover_target(&agent, &prompt.to_error_message(), &mut HashSet::new())
                    .expect("the OpenAI key is still fresh");
            assert_eq!(target.spec, "openai-api:gpt-6.1-sol");
        }
        Ok(())
    }

    #[test]
    fn applying_failover_rechecks_source_membership_before_switching() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let mut pool = crate::auth::account_pool::AccountPool {
            members: vec!["anthropic-api".into(), "openai-api".into()],
            ..Default::default()
        };
        pool.save().unwrap();
        let provider = TwoAccountProvider {
            on_openai: Arc::new(StdMutex::new(false)),
            calls: Arc::new(StdMutex::new(Vec::new())),
        };
        let mut agent = Agent::new_with_session(
            Arc::new(provider.clone()),
            crate::tool::Registry::empty(),
            crate::session::Session::create(None, None),
            None,
        );
        let target =
            pick_failover_target(&agent, "HTTP 429 Too Many Requests", &mut HashSet::new())
                .expect("both accounts are initially enrolled");
        pool.excluded.push("anthropic-api".into());
        pool.save().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let error = apply_failover_target(&mut agent, &target, &tx).unwrap_err();
        assert!(error.to_string().contains("source account"));
        assert!(!*provider.on_openai.lock().unwrap());
        assert!(
            rx.try_recv().is_err(),
            "a canceled switch emits no model change"
        );
    }

    #[test]
    fn usage_limit_switches_pool_account_and_retries_same_turn() {
        let _guard = crate::storage::lock_test_env();
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let home = tempfile::tempdir().unwrap();
                let prev_home = jcode_env::var_os("JCODE_HOME");
                crate::env::set_var("JCODE_HOME", home.path());
                crate::config::Config::invalidate_cache();
                let pool = crate::auth::account_pool::AccountPool {
                    members: vec!["anthropic-api".into(), "openai-api".into()],
                    ..Default::default()
                };
                pool.save().unwrap();

                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let session = crate::session::Session::create_with_id(
                    "session_server_failover".into(),
                    None,
                    None,
                );
                let agent = Arc::new(Mutex::new(Agent::new_with_session(
                    provider_dyn,
                    registry,
                    session,
                    None,
                )));
                let (tx, mut rx) = mpsc::unbounded_channel();

                let result = process_message_with_server_failover(
                    Arc::clone(&agent),
                    "hello",
                    Vec::new(),
                    None,
                    tx,
                    true,
                )
                .await;

                let mut events = Vec::new();
                while let Ok(event) = rx.try_recv() {
                    events.push(event);
                }
                let calls = provider.calls.lock().unwrap().clone();
                let user_messages = agent
                    .lock()
                    .await
                    .messages()
                    .iter()
                    .filter(|message| {
                        message.role == crate::message::Role::User
                            && message.content.iter().any(|block| {
                                matches!(block, crate::message::ContentBlock::Text { text, .. }
                                if text.contains("hello"))
                            })
                    })
                    .count();
                match prev_home {
                    Some(value) => crate::env::set_var("JCODE_HOME", value),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
                crate::config::Config::invalidate_cache();

                assert!(
                    result.is_ok(),
                    "turn should succeed after failover: {result:?}"
                );
                assert_eq!(
                    calls.iter().map(|(openai, _)| *openai).collect::<Vec<_>>(),
                    vec![false, true],
                    "one failed request on the source, one retry on the target"
                );
                assert_eq!(calls[0].1, calls[1].1, "retry must resend the same history");
                assert_eq!(user_messages, 1, "the user message must not be duplicated");
                assert!(events.iter().any(|event| matches!(
                    event,
                    ServerEvent::ModelChanged { model, error: None, .. } if model == "gpt-6.1-sol"
                )));
                assert!(events.iter().any(|event| matches!(
                    event,
                    ServerEvent::ConnectionPhase { phase } if phase.starts_with("retrying on")
                )));
            });
    }

    #[test]
    fn server_initiated_turns_always_use_account_router() {
        let _guard = crate::storage::lock_test_env();
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let home = tempfile::tempdir().unwrap();
                let prev_home = jcode_env::var_os("JCODE_HOME");
                crate::env::set_var("JCODE_HOME", home.path());
                crate::config::Config::invalidate_cache();
                let pool = crate::auth::account_pool::AccountPool {
                    members: vec!["anthropic-api".into(), "openai-api".into()],
                    ..Default::default()
                };
                pool.save().unwrap();

                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let session = crate::session::Session::create_with_id(
                    "session_swarm_failover".into(),
                    None,
                    None,
                );
                let agent = Arc::new(Mutex::new(Agent::new_with_session(
                    provider_dyn,
                    registry,
                    session,
                    None,
                )));
                let (tx, _rx) = mpsc::unbounded_channel();
                let result = process_server_initiated_message(
                    Arc::clone(&agent),
                    "swarm task",
                    Vec::new(),
                    None,
                    tx,
                )
                .await;
                let calls = provider.calls.lock().unwrap().clone();
                match prev_home {
                    Some(value) => crate::env::set_var("JCODE_HOME", value),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
                crate::config::Config::invalidate_cache();

                assert!(result.is_ok(), "worker turn should fail over: {result:?}");
                assert_eq!(
                    calls.iter().map(|(openai, _)| *openai).collect::<Vec<_>>(),
                    vec![false, true]
                );
            });
    }

    #[test]
    fn disabled_clients_keep_the_original_error() {
        let _guard = crate::storage::lock_test_env();
        // Serialize process-wide environment outside the asynchronous runtime.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(async {
                let provider = TwoAccountProvider {
                    on_openai: Arc::new(StdMutex::new(false)),
                    calls: Arc::new(StdMutex::new(Vec::new())),
                };
                let provider_dyn: Arc<dyn Provider> = Arc::new(provider.clone());
                let registry = crate::tool::Registry::new(Arc::clone(&provider_dyn)).await;
                let agent = Arc::new(Mutex::new(Agent::new(provider_dyn, registry)));
                let (tx, _rx) = mpsc::unbounded_channel();
                let result = process_message_with_server_failover(
                    agent,
                    "hello",
                    Vec::new(),
                    None,
                    tx,
                    false,
                )
                .await;
                assert!(result.is_err());
                assert_eq!(provider.calls.lock().unwrap().len(), 1);
            });
    }

    #[test]
    fn prepared_switch_rechecks_source_membership_before_mutation() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        crate::config::Config::invalidate_cache();
        let provider = TwoAccountProvider {
            on_openai: Arc::new(StdMutex::new(false)),
            calls: Arc::new(StdMutex::new(Vec::new())),
        };
        let mut agent = Agent::new(Arc::new(provider.clone()), crate::tool::Registry::empty());
        // This could have been prepared while both accounts were enrolled.
        let target = FailoverTarget {
            selection: None,
            spec: "openai-api:gpt-6.1-sol".into(),
            label: "backup".into(),
        };
        crate::auth::account_pool::AccountPool {
            members: vec!["anthropic-api".into(), "openai-api".into()],
            excluded: vec!["anthropic-api".into()],
            ..Default::default()
        }
        .save()
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let error = apply_failover_target(&mut agent, &target, &tx).unwrap_err();
        assert!(error.to_string().contains("source account"), "{error}");
        assert!(!*provider.on_openai.lock().unwrap());
        assert!(rx.try_recv().is_err(), "no model change may be published");
        crate::config::Config::invalidate_cache();
    }

    #[test]
    fn context_and_generic_errors_do_not_switch_accounts() {
        // Context overflows are handled by compaction, not account switching.
        assert!(!error_wants_failover("context length exceeded"));
        assert!(!error_wants_failover("stream closed unexpectedly"));
    }
}
