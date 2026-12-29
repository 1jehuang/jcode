use super::ModelRoute;
use super::catalog_routes::{
    append_cursor_acp_routes, multiprovider_model_routes, remote_model_routes_fallback,
    remote_model_routes_lightweight_fallback, simplified_model_routes_for_picker,
};
use super::external::CURSOR_ACP_RUNTIME;
use super::{EventStream, Message, ModelCatalogRefreshSummary, ProviderRegistry, ToolDefinition};
use super::{
    enter_test_runtime, test_failing_cursor_acp_runtime, test_multi_provider_with_cursor,
    test_multi_provider_with_cursor_acp, test_multi_provider_with_openai,
    with_clean_provider_test_env,
};
use crate::provider::{ActiveProvider, Provider};

/// Cursor ACP advertises foundation models from multiple vendors under one
/// provider label. The names-only remote fallback must label every advertised
/// model as a `Cursor ACP` route instead of reclassifying `claude-*` /
/// `gpt-*` / `gemini-*` ids into Anthropic / OpenAI / Gemini routes.
#[test]
fn remote_fallback_labels_cursor_acp_models_under_cursor_acp() {
    let _guard = crate::storage::lock_test_env();

    let models = vec![
        "claude-opus-5[thinking=true,budget_tokens=10000]".to_string(),
        "gpt-5.3-codex[]".to_string(),
        "gemini-3.1-pro[]".to_string(),
        "grok-4.5[...]".to_string(),
        "default[]".to_string(),
    ];

    let routes = remote_model_routes_fallback(Some(CURSOR_ACP_RUNTIME), &models);

    assert_eq!(
        routes.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
        models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        "all advertised models should appear"
    );
    assert!(
        routes.iter().all(|r| r.provider == "Cursor ACP"
            && r.api_method == CURSOR_ACP_RUNTIME
            && r.available),
        "every route should be labeled Cursor ACP, not reclassified by prefix"
    );
    assert!(
        !routes
            .iter()
            .any(|r| r.provider == "Anthropic" || r.provider == "OpenAI" || r.provider == "Gemini"),
        "no model should be reclassified into a local credential route"
    );
}

/// The lightweight fallback (used for large names-only catalogs) must also
/// use the `Cursor ACP` display label instead of the raw `cursor-acp` key.
#[test]
fn remote_lightweight_fallback_uses_cursor_acp_display_label() {
    let _guard = crate::storage::lock_test_env();

    let models = vec![
        "claude-opus-5[thinking=true]".to_string(),
        "gpt-5.3-codex[]".to_string(),
    ];

    let routes = remote_model_routes_lightweight_fallback(
        Some(CURSOR_ACP_RUNTIME),
        &models,
        "claude-opus-5[thinking=true]",
    );

    assert!(routes.iter().all(|r| {
        r.provider == "Cursor ACP" && r.api_method == CURSOR_ACP_RUNTIME && r.available
    }));
}

/// The simplified model picker (TUI `/model` fast snapshot) must also label
/// every Cursor ACP model under the `Cursor ACP` provider instead of
/// reclassifying them by prefix into Anthropic/OpenAI/Gemini routes.
#[test]
fn simplified_picker_labels_cursor_acp_models_under_cursor_acp() {
    let _guard = crate::storage::lock_test_env();

    let models = vec![
        "claude-opus-5[thinking=true,budget_tokens=10000]".to_string(),
        "gpt-5.3-codex[]".to_string(),
        "gemini-3.1-pro[]".to_string(),
        "grok-4.5[...]".to_string(),
        "default[]".to_string(),
    ];

    let routes = simplified_model_routes_for_picker(
        CURSOR_ACP_RUNTIME,
        "claude-opus-5[thinking=true]",
        models.clone(),
    );

    assert_eq!(
        routes.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
        models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        "all advertised models should appear"
    );
    assert!(
        routes.iter().all(|r| r.provider == "Cursor ACP"
            && r.api_method == CURSOR_ACP_RUNTIME
            && r.available),
        "every route should be labeled Cursor ACP, not reclassified by prefix"
    );
    assert!(
        !routes
            .iter()
            .any(|r| r.provider == "Anthropic" || r.provider == "OpenAI" || r.provider == "Gemini"),
        "no model should be reclassified into a local credential route"
    );
}

/// When Cursor ACP has not yet discovered any models, the simplified picker
/// should still show the current model as a `Cursor ACP` route (not a generic
/// `"current"` route) so it matches the CLI's `model_routes()` output.
#[test]
fn simplified_picker_cursor_acp_empty_models_falls_back_to_current_model() {
    let _guard = crate::storage::lock_test_env();

    let routes = simplified_model_routes_for_picker(
        CURSOR_ACP_RUNTIME,
        "claude-opus-5[thinking=true]",
        Vec::<String>::new(),
    );

    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].model, "claude-opus-5[thinking=true]");
    assert_eq!(routes[0].provider, "Cursor ACP");
    assert_eq!(routes[0].api_method, CURSOR_ACP_RUNTIME);
    assert!(routes[0].available);
}

/// When the `cursor_acp` pool slot is populated, the TUI `/model` picker
/// (`multiprovider_model_routes`) must surface Cursor ACP routes regardless of
/// the active `ActiveProvider`. This reproduces the `--provider auto` scenario
/// where Cursor ACP previously never appeared because the slot was missing.
#[test]
fn multiprovider_model_routes_includes_cursor_acp_when_slot_is_populated() {
    with_clean_provider_test_env(|| {
        // The populated-slot test uses test_multi_provider_with_cursor_acp
        // (openai=None, anthropic=None), so multiprovider_model_routes does
        // not spawn any background catalog-refresh tasks and needs no runtime
        // guard. Use OpenAI as the active provider to simulate --provider auto
        // (or any non-cursor-acp active provider). Cursor ACP is selected via
        // the external active-provider mechanism, not via ActiveProvider.
        let provider = test_multi_provider_with_cursor_acp();
        let routes = multiprovider_model_routes(&provider);

        let cursor_acp_routes: Vec<&ModelRoute> = routes
            .iter()
            .filter(|r| r.provider == "Cursor ACP" && r.api_method == "cursor-acp")
            .collect();

        assert!(
            !cursor_acp_routes.is_empty(),
            "multiprovider_model_routes should include Cursor ACP routes when the slot is populated, got: {routes:?}"
        );
        assert!(
            cursor_acp_routes.iter().all(|r| r.available),
            "all Cursor ACP routes should be available"
        );
    });
}

/// When the `cursor_acp` pool slot is empty, no Cursor ACP routes should leak
/// into the picker output.
#[test]
fn multiprovider_model_routes_has_no_cursor_acp_when_slot_is_empty() {
    with_clean_provider_test_env(|| {
        // The empty-slot test uses test_multi_provider_with_openai (openai=Some),
        // so multiprovider_model_routes may spawn a background OpenAI catalog
        // refresh via tokio::spawn. Enter a runtime context so the spawn does
        // not panic.
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        let provider = test_multi_provider_with_openai();
        let routes = multiprovider_model_routes(&provider);

        assert!(
            routes
                .iter()
                .all(|r| !(r.provider == "Cursor ACP" && r.api_method == "cursor-acp")),
            "no Cursor ACP routes expected when slot is empty, got: {routes:?}"
        );
    });
}

/// `cursor_acp_provider()` returns the registered Cursor ACP runtime when the
/// `cursor_acp` slot is populated.
#[test]
fn cursor_acp_provider_returns_runtime_when_slot_is_populated() {
    let provider = test_multi_provider_with_cursor_acp();
    let cursor_acp = provider
        .cursor_acp_provider()
        .expect("cursor-acp slot should be populated");
    assert_eq!(cursor_acp.name(), "cursor-acp");
}

/// `cursor_acp_provider()` returns `None` when no Cursor ACP runtime is
/// registered (the `cursor_acp` slot is empty).
#[test]
fn cursor_acp_provider_is_none_when_slot_is_empty() {
    let provider = test_multi_provider_with_cursor();
    assert!(
        provider.cursor_acp_provider().is_none(),
        "cursor-acp slot should be empty"
    );
}

/// `set_active_provider_external` stores the external runtime key and
/// `active_external_provider` round-trips it back.
#[test]
fn set_active_provider_external_round_trips_via_active_external_provider() {
    let provider = test_multi_provider_with_cursor_acp();
    provider.set_active_provider_external("cursor-acp");
    assert_eq!(
        provider.active_external_provider().as_deref(),
        Some("cursor-acp")
    );
}

/// `active_external_provider()` returns `None` when no external runtime has
/// been activated.
#[test]
fn active_external_provider_is_none_without_setting() {
    let provider = test_multi_provider_with_cursor_acp();
    assert_eq!(provider.active_external_provider(), None);
}

/// `append_cursor_acp_routes` appends the Cursor ACP model routes when the
/// `cursor_acp` slot is populated.
#[test]
fn append_cursor_acp_routes_appends_when_slot_is_populated() {
    let provider = test_multi_provider_with_cursor_acp();
    let mut routes = Vec::new();
    append_cursor_acp_routes(&provider, &mut routes);
    assert!(!routes.is_empty(), "cursor-acp routes should be appended");
    assert!(
        routes
            .iter()
            .all(|r| { r.provider == "Cursor ACP" && r.api_method == "cursor-acp" && r.available })
    );
    // The stub advertises three models.
    assert_eq!(routes.len(), 3);
}

/// `append_cursor_acp_routes` is a no-op when no Cursor ACP runtime is
/// registered (no routes are appended to the supplied vec).
#[test]
fn append_cursor_acp_routes_is_noop_when_slot_is_empty() {
    let provider = test_multi_provider_with_cursor();
    let mut routes = Vec::new();
    append_cursor_acp_routes(&provider, &mut routes);
    assert!(
        routes.is_empty(),
        "no cursor-acp routes should be appended when the slot is empty, got: {routes:?}"
    );
}

/// `spawn_cursor_acp_catalog_refresh_if_needed` bails out before spawning when
/// no Cursor ACP runtime is registered, so it must not panic outside a tokio
/// runtime context. This is the only deterministic path: the populated-provider
/// path calls `tokio::spawn` on a fire-and-forget task guarded by a
/// process-global in-flight atomic (`CURSOR_ACP_REFRESH_IN_FLIGHT`) that cannot
/// be reset from tests, and observes completion only after a live `prefetch`
/// (which spawns the real `agent acp` subprocess). That path is therefore not
/// unit-testable without a subprocess and is intentionally skipped here.
#[test]
fn spawn_cursor_acp_catalog_refresh_is_noop_when_slot_is_empty() {
    let provider = test_multi_provider_with_cursor();
    // Must return early without touching the in-flight guard or calling
    // tokio::spawn (which would panic without a runtime context).
    provider.spawn_cursor_acp_catalog_refresh_if_needed();
}

/// Saving a Cursor ACP route as the default (Ctrl+O in the picker) must keep
/// the cursor-acp provider key so the next startup re-instantiates the ACP
/// runtime instead of falling back to a bare model name routed through Auto
/// (previously OpenAI). Regression guard for the Greptile finding: the
/// selection used to drop the provider for `cursor-acp` routes because
/// `default_model_selection_from_route` had no `CursorAcp` arm.
#[test]
fn default_model_selection_from_route_preserves_cursor_acp_route() {
    let selection = crate::provider::MultiProvider::default_model_selection_from_route(
        "gpt-5.3-codex[]",
        CURSOR_ACP_RUNTIME,
        "Cursor ACP",
    );
    assert_eq!(
        selection.provider_key.as_deref(),
        Some("cursor-acp"),
        "Ctrl+O on a Cursor ACP route must persist the cursor-acp provider key"
    );
    assert_eq!(
        selection.model_spec, "gpt-5.3-codex[]",
        "the ACP runtime consumes bare advertised ids; no prefix is needed"
    );
}

/// When a Cursor ACP external runtime is the effective active provider, the
/// compaction capability must follow it: `supports_compaction` routes through
/// `cursor_acp_provider()` instead of falling back to the previous
/// `ActiveProvider` (default OpenAI in the fixture, whose slot is empty here).
/// Regression guard: before the fix, selecting the external provider left all
/// compaction decisions on the previously selected provider.
#[test]
fn compaction_capability_follows_active_external_provider() {
    let provider = test_multi_provider_with_cursor_acp();
    // Without the external selection, the fixture's ActiveProvider::OpenAI
    // slot is empty, so compaction must be unsupported.
    assert!(
        !Provider::supports_compaction(&provider),
        "empty OpenAI slot must not claim compaction"
    );

    provider.set_active_provider_external("cursor-acp");
    assert!(
        Provider::supports_compaction(&provider),
        "selecting the Cursor ACP external runtime must route compaction capability through it"
    );
    assert!(
        Provider::uses_jcode_compaction(&provider),
        "uses_jcode_compaction must also follow the external runtime"
    );
}

/// A failed catalog refresh under an active Cursor ACP external runtime must
/// surface as an error, not report success. Before the fix, `cursor-acp` had
/// no arm in the active-provider match in `refresh_catalogs`, so its refresh
/// failure was demoted to an optional-provider warning and a forced refresh
/// returned `Ok` with a stale catalog.
#[tokio::test]
async fn failed_refresh_under_active_cursor_acp_is_an_error() {
    let provider = test_multi_provider_with_cursor_acp();
    // Swap in a stub whose catalog refresh always fails.
    *provider
        .cursor_acp
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(test_failing_cursor_acp_runtime());

    provider.set_active_provider_external(CURSOR_ACP_RUNTIME);
    let result = Provider::refresh_model_catalog(&provider).await;
    assert!(
        result.is_err(),
        "refresh under an active Cursor ACP runtime must fail when the catalog refresh fails"
    );

    // When the external runtime is not selected, the same failure stays an
    // optional-provider warning and must not fail the fanout.
    provider.set_active_provider(ActiveProvider::OpenAI);
    let ok = Provider::prefetch_models(&provider).await;
    assert!(ok.is_ok(), "inactive cursor-acp failure must stay optional");
}

/// While Cursor ACP is selected, a previously selected compatible profile can
/// stay marked active in the profile slot. Its refresh failure (offline
/// endpoint, expired key) must stay optional: the successful Cursor ACP
/// catalog refresh is the user's actual selection and must report success.
#[tokio::test]
async fn stale_compatible_profile_failure_stays_optional_under_cursor_acp() {
    let provider = test_multi_provider_with_cursor_acp();
    // A compatible profile that fails every refresh, still marked active from
    // the pre-switch selection.
    #[derive(Clone, Default)]
    struct FailingProfileProbe;
    #[async_trait::async_trait]
    impl Provider for FailingProfileProbe {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            unreachable!("catalog refresh must not complete a prompt")
        }
        fn name(&self) -> &'static str {
            "stale-profile"
        }
        fn model(&self) -> String {
            "stale-fallback".into()
        }
        fn fork(&self) -> std::sync::Arc<dyn Provider> {
            std::sync::Arc::new(self.clone())
        }
        async fn prefetch_models(&self) -> anyhow::Result<()> {
            anyhow::bail!("stale profile endpoint offline")
        }
        async fn refresh_model_catalog(&self) -> anyhow::Result<ModelCatalogRefreshSummary> {
            anyhow::bail!("stale profile endpoint offline")
        }
    }
    let registry = ProviderRegistry::new(&provider);
    registry.install_compatible_profile("stale-profile", std::sync::Arc::new(FailingProfileProbe));
    registry.set_active_compatible_profile("stale-profile");

    // The ACP runtime itself refreshes fine.
    provider.set_active_provider_external(CURSOR_ACP_RUNTIME);
    let result = Provider::refresh_model_catalog(&provider).await;
    assert!(
        result.is_ok(),
        "a stale compatible profile's offline endpoint must not fail the active Cursor ACP refresh: {result:?}"
    );

    // Without Cursor ACP selected, the same active-profile failure must stay
    // a hard error so a broken active catalog is never silently accepted.
    provider.set_active_provider_external("other-external");
    let result = Provider::refresh_model_catalog(&provider).await;
    assert!(
        result.is_err(),
        "an active compatible profile failure must remain an error when cursor-acp is not selected"
    );
}

mod cursor_acp_switch_tests {
    use super::super::*;
    use super::CURSOR_ACP_RUNTIME;
    include!("cursor_acp_switch_tests.rs");
}
