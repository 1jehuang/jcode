//! Model-scoped image-input rejection clear on switch (greptile 4817310847).
//!
//! A switch used to wipe every rejection for the provider, so session B's
//! switch erased session A's record and the next image-bearing request in A
//! shipped pixels to the endpoint that had just refused them.

use super::*;

#[test]
fn model_switch_clears_only_the_switched_model_rejection() {
    use jcode_provider_core::provider_key;

    with_clean_provider_test_env(|| {
        let runtime = enter_test_runtime();
        let _enter = runtime.enter();

        let anthropic_stub = test_anthropic_runtime().with_image_support();
        let provider = MultiProvider {
            anthropic: RwLock::new(Some(anthropic_stub.clone() as Arc<dyn Provider>)),
            openai: RwLock::new(None),
            copilot_api: RwLock::new(None),
            antigravity: RwLock::new(None),
            gemini: RwLock::new(None),
            cursor: RwLock::new(None),
            cursor_acp: RwLock::new(None),
            bedrock: RwLock::new(None),
            openrouter: RwLock::new(None),
            catalog_scope: next_catalog_scope(),
            openai_compatible_profiles: RwLock::new(std::collections::HashMap::new()),
            active_openai_compatible_profile: RwLock::new(None),
            session_id: RwLock::new(None),
            working_dir: RwLock::new(None),
            active: RwLock::new(ActiveProvider::Claude),
            active_external: RwLock::new(None),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: Some(ActiveProvider::Claude),
            routes_memo: std::sync::Mutex::new(None),
            post_auth_refreshes_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        provider.set_active_provider(ActiveProvider::Claude);

        let key = provider_key(ActiveProvider::Claude);
        let model = "claude-opus-4-5";
        let other_model = "claude-haiku-4-5";
        anthropic_stub
            .set_model(model)
            .expect("stub accepts its own catalog models");
        super::image_capability::clear_image_input_overrides_for_provider(key);

        // Both models carry a live rejection (e.g. recorded by other sessions).
        for rejected_model in [model, other_model] {
            super::image_capability::record_image_input_rejection(
                Some(key),
                rejected_model,
                "model does not support image input",
            );
            assert!(
                !provider.supports_image_input()
                    || super::image_capability::image_input_rejected(key, rejected_model),
                "precondition: {rejected_model} must be rejected before the switch"
            );
            anthropic_stub
                .set_model(rejected_model)
                .expect("stub accepts its own catalog models");
        }
        anthropic_stub
            .set_model(model)
            .expect("stub accepts its own catalog models");

        // Switching away clears ONLY the switched model's record.
        provider
            .set_model("claude-opus-5")
            .expect("stub accepts its own model");
        assert!(
            !super::image_capability::image_input_rejected(key, model),
            "switching away from a rejected model must clear its own override"
        );
        assert!(
            super::image_capability::image_input_rejected(key, other_model),
            "a switch on one model must not erase another model's rejection"
        );

        super::image_capability::clear_image_input_overrides_for_provider(key);
    });
}
