//! Local catalog snapshots projected onto the accounts actually uploaded to the
//! gateway. A vault account is a credential route, never a model identifier.
use super::ServerlessGatewayProvider;
use crate::provider::{self, ModelRoute};

pub(super) fn routes(keys: &[String]) -> Vec<ModelRoute> {
    let mut routes = build_with_health(keys, models_for_key, |key| {
        super::routing_manifest::account_status(key)
            .available_at(chrono::Utc::now().timestamp_millis() as u64)
    });
    for route in &mut routes {
        if let Some(scope) = route.api_method.strip_prefix("openai-oauth@") {
            route.available &= !model_denied(scope, &route.model);
        }
    }
    routes
}

fn model_denied(scope: &str, model: &str) -> bool {
    provider::model_availability_for_scope(scope, model).state
        == provider::AccountModelAvailabilityState::Unavailable
}

/// Vault health is per login, not per model. If a local catalog rules out a
/// login for this model, resolve the permitted sibling here and send an exact
/// request. Otherwise the gateway could immediately rank that login first
/// again. Never persist this turn-local restriction as a manual account pin.
pub(super) fn restrict_model_denials(
    selection: &mut super::exact_route::Selection,
    keys: &[String],
) -> bool {
    if selection.provider != "openai"
        || !selection.allow_account_failover
        || selection.account_label().is_none()
    {
        return false;
    }
    let Some(route) = &selection.route else {
        return false;
    };
    if !keys
        .iter()
        .filter_map(|k| k.strip_prefix("openai:"))
        .any(|scope| model_denied(scope, &route.model))
    {
        return false;
    }
    prefer_ready_sibling(selection, keys, routes);
    true
}

/// Bootstrap from the uploaded slot ordering, never from the current global
/// login. A legacy/unlabelled OAuth key cannot identify an account, so leave
/// that route unbound rather than silently choosing a different saved login.
pub(super) fn initial_selection(provider: &str, keys: &[String]) -> super::exact_route::Selection {
    // The relay can be a separate process from the one that prepared the grant.
    if !super::mobile_relay::read_only() {
        crate::usage::hydrate_persisted_account_usage();
    }
    let config = &crate::config::config().provider;
    let configured =
        config
            .default_model
            .as_deref()
            .map(|model| match config.default_provider.as_deref() {
                Some(prefix)
                    if !model.contains(':')
                        && jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(
                            prefix,
                        )
                        .is_some() =>
                {
                    format!("{prefix}:{model}")
                }
                _ => model.to_owned(),
            });
    let catalog = |keys: &[String]| build(keys, models_for_key);
    // Resolve intent first. Simply hiding an unavailable account could move
    // a configured OAuth model to a paid API key or lose the configured model.
    let mut selected = configured_default_selection(configured.as_deref(), keys, catalog)
        .unwrap_or_else(|| initial_selection_with(provider, keys, catalog));
    if crate::config::config()
        .provider
        .same_provider_account_failover
    {
        prefer_ready_sibling(&mut selected, keys, routes);
    }
    selected
}

/// Preserve the gateway's normal failover source if there
/// isn't a healthy, pool-approved sibling offering exactly the same model.
fn prefer_ready_sibling(
    selected: &mut super::exact_route::Selection,
    keys: &[String],
    catalog: impl Fn(&[String]) -> Vec<ModelRoute>,
) {
    if !selected.allow_account_failover {
        return;
    }
    let Some(label) = selected.account_label() else {
        return;
    };
    let family = match selected.provider.as_str() {
        "anthropic" => "claude",
        "openai" => "openai",
        _ => return,
    };
    let source = crate::auth::account_pool::account_key(family, Some(&label));
    let Some(route) = selected.route.as_mut() else {
        return;
    };
    let supports = |key: &str| {
        catalog(&[key.to_owned()])
            .iter()
            .any(|r| r.available && r.model == route.model)
    };
    let pool = crate::auth::account_pool::AccountPool::load();
    let siblings: Vec<_> = keys
        .iter()
        .filter(|k| k.split_once(':').is_some_and(|(base, _)| base == family))
        .map(|k| (k.clone(), true))
        .collect();
    let (members, _) = pool.partition(&siblings);
    if !members.contains(&source.as_str()) {
        return;
    }
    // The gateway orders the same pool by priority and known headroom. Don't
    // bind the first uploaded login just because its status is still unknown.
    for key in members {
        let method = ServerlessGatewayProvider::pool_key_to_api_method(key);
        if jcode_provider_core::oauth_account_label(&method).is_some() && supports(key) {
            route.api_method = Some(method);
            return;
        }
    }
}

/// Honor the user's configured `[provider] default_model` at bootstrap so the
/// session starts on it instead of flashing the grant provider's default and
/// then being re-routed by the client.
fn configured_default_selection(
    configured: Option<&str>,
    keys: &[String],
    catalog: impl Fn(&[String]) -> Vec<ModelRoute>,
) -> Option<super::exact_route::Selection> {
    let configured = configured.map(str::trim).filter(|m| !m.is_empty())?;
    // The picker saves qualified model specs. Keep an explicit pin even if
    // the catalog is stale or the credential is missing: the gateway must
    // reject a missing login, never substitute a different one.
    if let Some((_, model)) = configured.split_once(':') {
        if !provider::is_listable_model_name(model)
            || crate::serverless_runtime::is_internal_codex_model(model)
        {
            return None;
        }
        return match super::exact_route::Selection::new(String::new()).select_spec(configured) {
            Ok(mut selection) => {
                selection.bind_implicit_subscription(keys);
                Some(selection)
            }
            Err(_) => {
                crate::logging::debug("Ignoring an invalid qualified default model");
                None
            }
        };
    }
    keys.iter().find_map(|key| {
        let (provider, family) = match key.split(':').next() {
            Some("claude" | "anthropic-api") => ("anthropic", "claude"),
            Some("openai" | "openai-api") => ("openai", "openai"),
            _ => return None,
        };
        // A bare model never authorizes replacing a subscription login
        // with a metered key, even when only the API catalog lists it.
        if matches!(key.as_str(), "openai-api" | "anthropic-api")
            && keys.iter().any(|k| k.split(':').next() == Some(family))
        {
            return None;
        }
        let method = ServerlessGatewayProvider::pool_key_to_api_method(key);
        if key.contains(':') && jcode_provider_core::oauth_account_label(&method).is_none() {
            return None;
        }
        if !super::exact_route::compatible(provider, Some(&method), configured)
            || crate::serverless_runtime::is_internal_codex_model(configured)
            || !provider::is_listable_model_name(configured)
        {
            return None;
        }
        if jcode_provider_core::core_provider_for_model(configured) != Some(family)
            && !catalog(std::slice::from_ref(key))
                .iter()
                .any(|r| r.model == configured && r.available)
        {
            return None;
        }
        Some(super::exact_route::Selection {
            provider: provider.to_owned(),
            allow_account_failover: jcode_provider_core::oauth_account_label(&method).is_some(),
            allow_model_fallback: false,
            reasoning_effort: None,
            route: Some(jcode_serverless::gateway::TurnRoute {
                model: configured.to_owned(),
                api_method: Some(method),
            }),
        })
    })
}

fn initial_selection_with(
    provider: &str,
    keys: &[String],
    catalog: impl Fn(&[String]) -> Vec<ModelRoute>,
) -> super::exact_route::Selection {
    let selection = super::exact_route::Selection::new(provider.to_owned());
    let Some(primary) = keys.iter().find(|key| {
        matches!(
            (provider, key.split(':').next()),
            ("anthropic", Some("claude" | "anthropic-api"))
                | ("openai", Some("openai" | "openai-api"))
        )
    }) else {
        return selection;
    };
    if matches!(primary.as_str(), "claude" | "openai") {
        return selection;
    }
    let method = ServerlessGatewayProvider::pool_key_to_api_method(primary);
    if primary.contains(':') && jcode_provider_core::oauth_account_label(&method).is_none() {
        return selection;
    }
    let routes = catalog(std::slice::from_ref(primary));
    let preferred = if provider == "openai" {
        jcode_provider_core::DEFAULT_OPENAI_MODEL
    } else {
        jcode_provider_core::DEFAULT_CLAUDE_MODEL
    };
    let available = routes.iter().filter(|route| route.available);
    let route = available
        .clone()
        .find(|route| route.model == preferred)
        .or_else(|| {
            let ids: Vec<_> = available
                .clone()
                .map(|route| route.model.as_str())
                .collect();
            let best = crate::auth::lifecycle::ranked_flagship_for_provider(provider, &ids)?;
            available.clone().find(|route| route.model == best)
        })
        .or_else(|| available.into_iter().next());
    let Some(route) = route else {
        return selection;
    };
    super::exact_route::Selection {
        provider: provider.to_owned(),
        allow_account_failover: true,
        allow_model_fallback: true,
        reasoning_effort: None,
        route: Some(jcode_serverless::gateway::TurnRoute {
            model: route.model.clone(),
            api_method: Some(method),
        }),
    }
}

/// Bootstrap happens before catalog prefetch. Reconcile the *model* of an
/// automatic choice against this same login at submission, never the current
/// global login, another uploaded key, or the first alphabetical catalog row.
pub(super) async fn reconcile_openai_default(
    selected: &mut super::exact_route::Selection,
    first_turn: bool,
) {
    if !selected.allow_model_fallback
        || selected.provider != "openai"
        || super::mobile_relay::read_only()
    {
        return;
    }
    let Some(scope) = selected.account_label() else {
        return;
    };
    let Some(route) = selected.route.as_mut() else {
        return;
    };
    if first_turn && provider::cached_openai_model_ids_for_scope(&scope).is_none() {
        let key = format!("openai:{scope}");
        // Discovery is best effort. Don't hold up a first message if the
        // catalog endpoint is offline. The gateway can still repair a denial.
        if ServerlessGatewayProvider::vault_provider_keys().contains(&key)
            && !matches!(
                tokio::time::timeout(std::time::Duration::from_secs(2), refresh_key(&key, false))
                    .await,
                Ok(Ok(()))
            )
        {
            crate::logging::debug(
                "serverless: OpenAI default discovery unavailable before first turn",
            );
        }
    }
    if provider::model_availability_for_scope(&scope, &route.model).state
        == provider::AccountModelAvailabilityState::Unavailable
        && let Some(model) = provider::get_best_available_openai_model_for_scope(&scope)
        && super::exact_route::compatible("openai", route.api_method.as_deref(), &model)
        && selected.reasoning_effort.as_deref().is_none_or(|effort| {
            jcode_provider_core::inferred_reasoning_efforts(Some("openai"), Some(&model))
                .contains(&effort)
        })
    {
        route.model = model;
    }
}

/// Refresh the same local credential-scoped catalogs used by the native
/// providers. Discovery does not mutate the session's remote account/model pin.
pub(super) async fn refresh(keys: &[String], force: bool) -> anyhow::Result<()> {
    use futures::{FutureExt, StreamExt, stream};
    let mut seen = std::collections::HashSet::new();
    let keys: Vec<_> = keys
        .iter()
        .filter(|key| seen.insert((*key).clone()))
        .cloned()
        .collect();
    let jobs: Vec<futures::future::BoxFuture<'static, Result<(), String>>> = keys
        .into_iter()
        .map(|key| {
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(30), refresh_key(&key, force))
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                    .map_err(|error| format!("{key}: {error}"))
            }
            .boxed()
        })
        .collect();
    let mut jobs = stream::iter(jobs).buffer_unordered(2);
    let mut failures = Vec::new();
    while let Some(result) = jobs.next().await {
        if let Err(error) = result {
            failures.push(error);
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "Remote route catalog refresh failed: {}",
        failures.join(" | ")
    );
    Ok(())
}

async fn refresh_key(key: &str, force: bool) -> anyhow::Result<()> {
    let (base, label) = key
        .split_once(':')
        .map_or((key, None), |(base, label)| (base, Some(label)));
    match base {
        "claude" | "anthropic-api" => {
            let oauth = base == "claude";
            let scope = if oauth {
                label
                    .map(|label| format!("oauth::{label}"))
                    .unwrap_or_else(|| provider::anthropic_catalog_scope_for_route(true))
            } else {
                provider::anthropic_catalog_scope_for_route(false)
            };
            if !force && !provider::should_refresh_anthropic_model_catalog_for_scope(&scope) {
                return Ok(());
            }
            let catalog = if oauth {
                let credential = match label {
                    Some(label) => crate::auth::claude::load_credentials_for_account(label)?,
                    None => crate::auth::claude::load_credentials()?,
                };
                provider::fetch_anthropic_model_catalog_oauth(&credential.access_token).await?
            } else {
                provider::fetch_anthropic_model_catalog(
                    &provider::anthropic::load_anthropic_api_key()?,
                )
                .await?
            };
            anyhow::ensure!(
                !catalog.available_models.is_empty(),
                "catalog returned no models"
            );
            provider::persist_anthropic_model_catalog_for_scope(&scope, &catalog);
            provider::populate_anthropic_models_for_scope(&scope, catalog.available_models);
            provider::populate_context_limits(catalog.context_limits);
        }
        "openai" | "openai-api" => {
            let oauth = base == "openai";
            let oauth_scope = oauth.then(|| {
                label
                    .map(str::to_owned)
                    .unwrap_or_else(|| provider::openai_catalog_scope_for_credential(true, ""))
            });
            if let Some(scope) = &oauth_scope {
                // A disk cache hit populates the in-memory freshness state.
                drop(provider::cached_openai_model_ids_for_scope(scope));
                if !force && !provider::should_refresh_openai_model_catalog_for_scope(scope) {
                    return Ok(());
                }
            }
            let token = if oauth {
                match label {
                    Some(label) => crate::auth::codex::load_credentials_for_account(label)?,
                    None => crate::auth::codex::load_oauth_credentials()?,
                }
                .access_token
            } else {
                crate::auth::codex::load_api_key_credentials()?.access_token
            };
            let scope = oauth_scope
                .unwrap_or_else(|| provider::openai_catalog_scope_for_credential(false, &token));
            drop(provider::cached_openai_model_ids_for_scope(&scope));
            if !force && !provider::should_refresh_openai_model_catalog_for_scope(&scope) {
                return Ok(());
            }
            let catalog = if oauth {
                provider::fetch_openai_model_catalog(&token).await?
            } else {
                provider::fetch_openai_api_key_model_catalog(&token).await?
            };
            anyhow::ensure!(
                !catalog.available_models.is_empty(),
                "catalog returned no models"
            );
            provider::persist_openai_model_catalog_for_scope(&scope, &catalog);
            provider::populate_account_models_for_scope(&scope, catalog.available_models);
            provider::populate_context_limits(catalog.context_limits);
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn models_for_key(key: &str) -> Vec<String> {
    let (base, label) = key
        .split_once(':')
        .map_or((key, None), |(b, l)| (b, Some(l)));
    match base {
        "claude" => {
            let scope = label
                .map(|label| format!("oauth::{label}"))
                .unwrap_or_else(|| provider::anthropic_catalog_scope_for_route(true));
            provider::known_anthropic_model_ids_for_scope(&scope)
        }
        "anthropic-api" => provider::known_anthropic_model_ids_for_scope(
            &provider::anthropic_catalog_scope_for_route(false),
        ),
        "openai" => {
            let scope = label
                .map(str::to_owned)
                .unwrap_or_else(|| provider::openai_catalog_scope_for_credential(true, ""));
            provider::cached_openai_model_ids_for_scope(&scope)
                .unwrap_or_else(|| {
                    provider::ALL_OPENAI_MODELS
                        .iter()
                        .map(|m| (*m).to_owned())
                        .collect()
                })
                .into_iter()
                .filter(|model| !jcode_provider_core::is_openai_api_only_pro_model(model))
                .collect()
        }
        "openai-api" => {
            if let Ok(key) = crate::auth::codex::load_api_key_credentials()
                && let Some(models) = provider::cached_openai_model_ids_for_scope(
                    &provider::openai_catalog_scope_for_credential(false, &key.access_token),
                )
            {
                return models;
            }
            provider::ALL_OPENAI_MODELS
                .iter()
                .map(|m| (*m).to_owned())
                .collect()
        }
        // Do not fabricate a model from a provider name when its catalog is
        // unavailable. Other native catalogs can be projected here when wired.
        _ => Vec::new(),
    }
}

fn build(keys: &[String], models: impl Fn(&str) -> Vec<String>) -> Vec<ModelRoute> {
    build_with_health(keys, models, |_| true)
}

fn build_with_health(
    keys: &[String],
    models: impl Fn(&str) -> Vec<String>,
    ready: impl Fn(&str) -> bool,
) -> Vec<ModelRoute> {
    let mut seen = std::collections::HashSet::new();
    keys.iter()
        .flat_map(|key| {
            let available = ready(key);
            let method = ServerlessGatewayProvider::pool_key_to_api_method(key);
            let display = ServerlessGatewayProvider::pool_key_display(key);
            models(key).into_iter().map(move |model| ModelRoute {
                model,
                provider: display.clone(),
                api_method: method.clone(),
                available,
                detail: format!("serverless: {display}"),
                cheapness: None,
                usage: None,
            })
        })
        .filter(|route| provider::is_listable_model_name(&route.model))
        .filter(|route| !crate::serverless_runtime::is_internal_codex_model(&route.model))
        .filter(|route| {
            let provider = if route.api_method.starts_with("openai-") {
                "openai"
            } else {
                "anthropic"
            };
            super::exact_route::compatible(provider, Some(&route.api_method), &route.model)
        })
        .filter(|route| seen.insert((route.model.clone(), route.api_method.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_uses_only_ready_same_model_oauth_siblings_at_bootstrap() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let keys = ["openai:busy", "openai-api", "openai:wrong", "openai:ready"].map(str::to_owned);
        let models = |k: &str| {
            vec![
                if k == "openai:wrong" {
                    "gpt-other"
                } else {
                    "gpt-future"
                }
                .to_owned(),
            ]
        };
        let catalog = |keys: &[String]| build_with_health(keys, models, |k| k != "openai:busy");
        let mut selected = initial_selection_with("openai", &keys, |keys| build(keys, models));
        let mut pinned = selected.clone();
        pinned.allow_account_failover = false;
        prefer_ready_sibling(&mut pinned, &keys, catalog);
        assert_eq!(pinned.account_label().as_deref(), Some("busy"));
        prefer_ready_sibling(&mut selected, &keys[..3], catalog);
        assert_eq!(selected.account_label().as_deref(), Some("busy"));
        let mut pool = crate::auth::account_pool::AccountPool::default();
        pool.excluded.push("openai:ready".into());
        pool.save().unwrap();
        prefer_ready_sibling(&mut selected, &keys, catalog);
        assert_eq!(selected.account_label().as_deref(), Some("busy"));
        pool.excluded.clear();
        pool.save().unwrap();
        prefer_ready_sibling(&mut selected, &keys, catalog);
        assert_eq!(selected.account_label().as_deref(), Some("ready"));
        assert_eq!(selected.route.unwrap().model, "gpt-future");
    }

    #[test]
    fn default_session_pins_uploaded_primary_account_and_actual_model() {
        let keys = [
            "claude:uploaded",
            "claude:other",
            "anthropic-api",
            "openai:work",
        ]
        .map(str::to_owned);
        let selected = initial_selection_with("anthropic", &keys, |keys| {
            assert_eq!(keys, &["claude:uploaded"]);
            build(keys, |_| vec!["claude-future-2099".into()])
        });
        assert_eq!(selected.account_label().as_deref(), Some("uploaded"));
        assert!(selected.allow_account_failover);
        let manual = selected
            .select(
                "claude-oauth@uploaded:claude-future-2099",
                "https://runtime.jcode.sh",
            )
            .unwrap();
        assert!(!manual.allow_account_failover);
        assert_eq!(manual.account_label(), selected.account_label());
        assert_eq!(selected.route.unwrap().model, "claude-future-2099");
        let selected = initial_selection_with("openai", &keys, |keys| {
            assert_eq!(keys, &["openai:work"]);
            build(keys, |_| vec!["gpt-future-2099".into()])
        });
        assert_eq!(selected.account_label().as_deref(), Some("work"));
        assert_eq!(
            selected.route.unwrap().api_method.as_deref(),
            Some("openai-oauth@work")
        );
    }

    #[test]
    fn configured_default_model_wins_over_grant_provider_default() {
        let keys = ["claude:otter", "openai:otter"].map(str::to_owned);
        let selected = configured_default_selection(Some("gpt-future-2099"), &keys, |keys| {
            let gpt = keys[0].starts_with("openai");
            build(keys, move |_| {
                vec![
                    if gpt {
                        "gpt-future-2099"
                    } else {
                        "claude-future-2099"
                    }
                    .into(),
                ]
            })
        })
        .expect("configured model is routable");
        assert_eq!(selected.provider, "openai");
        assert_eq!(
            selected.route.unwrap().api_method.as_deref(),
            Some("openai-oauth@otter")
        );
        assert!(
            configured_default_selection(Some("missing"), &keys, |keys| build(keys, |_| vec![
                "gpt-future-2099".into()
            ]))
            .is_none()
        );
    }

    #[test]
    fn configured_oauth_method_pins_the_model_not_the_default_account() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        for (family, model) in [("openai", "gpt-6.3-astra"), ("claude", "claude-opus-5-5")] {
            let keys = [
                "other:unrelated".to_owned(),
                format!("{family}:spent"),
                format!("{family}:healthy"),
                "openai-api".to_owned(),
                "anthropic-api".to_owned(),
            ];
            let models = |_: &str| vec![model.to_owned()];
            let select = |spec: &str| {
                configured_default_selection(Some(spec), &keys, |keys| build(keys, models)).unwrap()
            };
            let catalog =
                |keys: &[String]| build_with_health(keys, models, |k| !k.ends_with(":spent"));
            // default_provider = "openai-oauth" plus a bare default_model
            // takes the same path as a credential-qualified default_model.
            let mut selected = select(&format!("{family}-oauth:{model}"));
            assert_eq!(selected.account_label().as_deref(), Some("spent"));
            assert!(selected.allow_account_failover && !selected.allow_model_fallback);
            prefer_ready_sibling(&mut selected, &keys, catalog);
            assert_eq!(selected.account_label().as_deref(), Some("healthy"));
            assert_eq!(selected.route.unwrap().model, model);

            let mut pinned = select(&format!("{family}-oauth@spent:{model}"));
            prefer_ready_sibling(&mut pinned, &keys, catalog);
            assert_eq!(pinned.account_label().as_deref(), Some("spent"));
            assert!(!pinned.allow_account_failover && !pinned.allow_model_fallback);
        }
    }

    #[test]
    fn restored_implicit_login_uses_the_uploaded_primary_and_honors_late_model_denials() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let model = "gpt-future-routing-2099";
        let labels = ["router-a", "router-b", "router-c"];
        let keys = labels.map(|label| format!("openai:{label}"));
        let _keys =
            jcode_env::EnvVarGuard::set(super::super::SERVERLESS_VAULT_KEYS_ENV, keys.join(","));
        for label in labels {
            provider::populate_account_models_for_scope(label, vec![model.to_owned()]);
        }
        let relay = super::super::exact_route::Selection::new("openai".into());
        let mut selected = relay
            .select(&format!("openai-oauth:{model}"), "http://127.0.0.1:1")
            .unwrap();
        assert_eq!(selected.account_label().as_deref(), Some("router-a"));
        assert!(selected.allow_account_failover && !selected.allow_model_fallback);
        assert!(!restrict_model_denials(&mut selected, &keys));
        let mut pinned = relay
            .select(
                &format!("openai-oauth@router-a:{model}"),
                "http://127.0.0.1:1",
            )
            .unwrap();
        for label in &labels[..2] {
            provider::models::record_model_unavailable_for_scope(
                label,
                model,
                "not available for your account",
            );
        }
        assert!(restrict_model_denials(&mut selected, &keys));
        assert_eq!(selected.account_label().as_deref(), Some("router-c"));
        assert_eq!(selected.route.as_ref().unwrap().model, model);
        assert!(selected.allow_account_failover);
        assert!(!restrict_model_denials(&mut pinned, &keys));
        assert_eq!(pinned.account_label().as_deref(), Some("router-a"));
        for label in &labels[..2] {
            provider::models::clear_model_unavailable_for_scope(label, model);
        }
        assert!(!restrict_model_denials(&mut selected, &keys));
    }

    #[test]
    fn configured_oauth_default_never_guesses_a_login_or_substitutes_an_api_key() {
        for keys in [
            vec!["openai-api", "claude:other"],
            vec!["openai", "openai:other"],
            vec!["openai:bad@label", "openai:other"],
        ] {
            let keys: Vec<_> = keys.into_iter().map(str::to_owned).collect();
            let selected = configured_default_selection(
                Some("openai-oauth:gpt-6.3-astra"),
                &keys,
                |_| unreachable!(),
            )
            .unwrap();
            assert!(!selected.allow_account_failover);
            assert_eq!(
                selected.route.unwrap().api_method.as_deref(),
                Some("openai-oauth")
            );
        }
    }

    #[test]
    fn configured_models_keep_their_billing_route_and_pin() {
        for (oauth, api, model) in [
            ("openai", "openai-api", "gpt-6.1-sol"),
            ("claude", "anthropic-api", "claude-opus-5-5"),
        ] {
            for keys in [[oauth, api], [api, oauth]] {
                let keys = keys.map(str::to_owned);
                let select = |spec: &str| {
                    configured_default_selection(Some(spec), &keys, |keys| {
                        build(keys, |key| {
                            if key == api {
                                vec![model.to_owned()]
                            } else {
                                vec![]
                            }
                        })
                    })
                    .unwrap()
                };
                let bare = select(model);
                assert_eq!(
                    bare.explicit_credential(),
                    Some(jcode_provider_core::ResolvedCredential::Oauth)
                );
                assert!(!bare.allow_account_failover && !bare.allow_model_fallback);
                let named = select(&format!("{oauth}-oauth@work:{model}"));
                assert_eq!(named.account_label().as_deref(), Some("work"));
                assert!(!named.allow_account_failover && !named.allow_model_fallback);
                let metered = select(&format!("{api}:{model}"));
                assert_eq!(
                    metered.explicit_credential(),
                    Some(jcode_provider_core::ResolvedCredential::ApiKey)
                );
                assert!(!metered.allow_account_failover && !metered.allow_model_fallback);
            }
        }
    }

    #[tokio::test]
    async fn first_prompt_uses_only_the_automatic_logins_latest_catalog() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let keys = ["openai:cold-login", "openai:another-login", "openai-api"].map(str::to_owned);
        let default = jcode_provider_core::DEFAULT_OPENAI_MODEL;
        let mut selected = initial_selection_with("openai", &keys, |keys| {
            build(keys, |_| vec![default.into()])
        });
        let mut manual = selected.select_spec(default).unwrap();
        assert!(manual.allow_account_failover && !manual.allow_model_fallback);
        provider::populate_account_models_for_scope("another-login", vec![default.into()]);
        provider::populate_account_models_for_scope(
            "cold-login",
            vec!["codex-auto-review".into(), "gpt-6-luna".into()],
        );
        reconcile_openai_default(&mut selected, true).await;
        reconcile_openai_default(&mut manual, true).await;
        assert_eq!(selected.account_label(), manual.account_label());
        assert_eq!(selected.account_label().as_deref(), Some("cold-login"));
        assert_eq!(manual.route.unwrap().model, default);
        assert_eq!(selected.route.unwrap().model, "gpt-6-luna");
    }

    #[test]
    fn default_session_never_guesses_a_different_login_or_credential() {
        let keys = ["claude", "claude:other", "anthropic-api"].map(str::to_owned);
        assert!(
            initial_selection_with("anthropic", &keys, |_| panic!(
                "unidentified primary must stay unbound"
            ))
            .route
            .is_none()
        );
        let keys = ["claude:primary", "claude:other"].map(str::to_owned);
        assert!(
            initial_selection_with("anthropic", &keys, |_| Vec::new())
                .route
                .is_none()
        );
        let keys = ["openai-api"].map(str::to_owned);
        let selected = initial_selection_with("openai", &keys, |keys| {
            build(keys, |_| vec!["gpt-future-2099".into()])
        });
        assert_eq!(
            selected.explicit_credential(),
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        );
        assert_eq!(selected.account_label(), None);
    }

    #[test]
    fn cached_future_models_are_discovered_without_cross_account_leakage() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        provider::populate_anthropic_models_for_scope(
            "oauth::router-test-otter",
            vec!["claude-future-2099".into()],
        );
        provider::populate_anthropic_models_for_scope(
            "oauth::router-test-work",
            vec!["claude-work-2100".into()],
        );
        provider::populate_account_models_for_scope(
            "router-test-personal",
            vec!["gpt-future-2099".into()],
        );
        let keys = [
            "claude:router-test-otter",
            "claude:router-test-work",
            "openai:router-test-personal",
        ]
        .map(str::to_owned);
        let routes = routes(&keys);
        assert!(
            routes
                .iter()
                .any(|route| route.model == "claude-future-2099"
                    && route.api_method == "claude-oauth@router-test-otter")
        );
        assert!(routes.iter().any(|route| route.model == "gpt-future-2099"
            && route.api_method == "openai-oauth@router-test-personal"));
        assert!(
            !routes
                .iter()
                .any(|route| route.model == "claude-future-2099"
                    && route.api_method == "claude-oauth@router-test-work")
        );
    }

    #[test]
    fn exhausted_uploaded_accounts_are_visible_but_not_fallback_candidates() {
        let keys = ["claude:empty", "claude:ready"].map(str::to_owned);
        let routes = build_with_health(
            &keys,
            |_| vec!["claude-future".into()],
            |key| key == "claude:ready",
        );
        assert_eq!(routes.len(), 2);
        assert!(!routes[0].available);
        assert!(routes[1].available);
    }

    #[test]
    fn future_models_keep_each_saved_account_and_api_identity() {
        let keys = [
            "claude:otter",
            "claude:work",
            "anthropic-api",
            "claude:otter",
        ]
        .map(str::to_owned);
        let routes = build(&keys, |_| vec!["claude-future-2099".into()]);
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[0].api_method, "claude-oauth@otter");
        assert_eq!(routes[1].api_method, "claude-oauth@work");
        assert_eq!(routes[2].api_method, "anthropic-api-key");
        for route in routes {
            assert_eq!(route.model, "claude-future-2099");
            let selected = super::super::exact_route::Selection::new("openai".into())
                .select(
                    &format!("{}:{}", route.api_method, route.model),
                    "https://runtime.jcode.sh",
                )
                .unwrap();
            assert_eq!(
                selected.route.unwrap().api_method.as_deref(),
                Some(route.api_method.as_str())
            );
        }
    }

    #[test]
    fn missing_catalog_does_not_turn_provider_into_a_model() {
        assert!(build(&["unknown".into()], |_| vec![]).is_empty());
    }

    #[test]
    fn oauth_does_not_advertise_platform_only_models() {
        let routes = build(&["openai:a".into(), "openai-api".into()], |_| {
            vec!["gpt-5.4-pro".into()]
        });
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].api_method, "openai-api-key");
    }

    #[test]
    fn cached_catalog_discovers_arbitrary_model_for_named_account() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        provider::populate_anthropic_models_for_scope(
            "oauth::routing-catalog-test",
            vec!["claude-future-2099".into()],
        );
        let routes = routes(&["claude:routing-catalog-test".into()]);
        assert!(
            routes
                .iter()
                .any(|route| route.model == "claude-future-2099"
                    && route.api_method == "claude-oauth@routing-catalog-test")
        );
        assert!(!routes.iter().any(|route| route.model == "anthropic"));
    }

    #[test]
    fn distinct_openai_account_catalogs_do_not_leak_models() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        provider::populate_account_models_for_scope(
            "routing-personal",
            vec!["gpt-future-personal-2099".into()],
        );
        provider::populate_account_models_for_scope(
            "routing-work",
            vec!["gpt-future-work-2099".into()],
        );
        let routes = routes(&[
            "openai:routing-personal".into(),
            "openai:routing-work".into(),
        ]);
        assert!(
            routes
                .iter()
                .any(|route| route.model == "gpt-future-personal-2099"
                    && route.api_method == "openai-oauth@routing-personal")
        );
        assert!(
            routes
                .iter()
                .any(|route| route.model == "gpt-future-work-2099"
                    && route.api_method == "openai-oauth@routing-work")
        );
        assert!(
            !routes
                .iter()
                .any(|route| route.model == "gpt-future-personal-2099"
                    && route.api_method == "openai-oauth@routing-work")
        );
    }

    #[tokio::test]
    async fn forced_refresh_bypasses_fresh_cache_and_keeps_last_good_on_failure() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let scope = "oauth::routing-refresh-no-credential";
        let key = "claude:routing-refresh-no-credential";
        provider::populate_anthropic_models_for_scope(scope, vec!["claude-future-2099".into()]);
        assert!(!provider::should_refresh_anthropic_model_catalog_for_scope(
            scope
        ));
        // A fresh prefetch does not need credentials or a network request.
        refresh_key(key, false).await.unwrap();
        // Force must attempt discovery even when fresh, so missing credentials
        // return an error instead of falsely claiming a successful refresh.
        assert!(refresh_key(key, true).await.is_err());
        assert!(models_for_key(key).contains(&"claude-future-2099".into()));

        let scope = "routing-refresh-openai-no-credential";
        let key = "openai:routing-refresh-openai-no-credential";
        provider::populate_account_models_for_scope(scope, vec!["gpt-future-2099".into()]);
        refresh_key(key, false).await.unwrap();
        assert!(refresh_key(key, true).await.is_err());
        assert!(models_for_key(key).contains(&"gpt-future-2099".into()));
    }
}
