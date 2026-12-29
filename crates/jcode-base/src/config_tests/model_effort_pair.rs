//! The default model and its effort variant persist as one locked write.

use super::*;

#[test]
fn combined_model_effort_save_writes_the_pair_atomically() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let dir = tempfile::TempDir::new().unwrap();
    crate::env::set_var("JCODE_HOME", dir.path());
    Config::invalidate_cache();
    let path = Config::path().unwrap();
    std::fs::write(
        &path,
        "[provider]\ndefault_model = 'model-a'\ndefault_provider = 'openai-api'\n",
    )
    .unwrap();

    // Two sessions pick different OpenAI models with different efforts. Each
    // call is one locked read-modify-write, so the file can only ever hold a
    // model paired with its own effort, never a mix. The first call is an
    // effort-only change (model-a is already the default): it must still
    // write the effort and report no model change.
    assert!(
        !Config::set_default_model_with_effort_if_changed(
            Some("model-a"),
            Some("openai-api"),
            Some("low")
        )
        .unwrap()
    );
    assert!(
        Config::set_default_model_with_effort_if_changed(
            Some("model-b"),
            Some("openai-api"),
            Some("high")
        )
        .unwrap()
    );
    Config::invalidate_cache();
    let cfg = Config::load();
    assert_eq!(cfg.provider.default_model.as_deref(), Some("model-b"));
    assert_eq!(
        cfg.provider.openai_reasoning_effort.as_deref(),
        Some("high"),
        "the saved effort must belong to the saved model"
    );

    // The same call routes the effort by the provider key, so a Claude
    // provider writes the Anthropic effort field, not the OpenAI one.
    assert!(
        Config::set_default_model_with_effort_if_changed(
            Some("claude-opus-5"),
            Some("claude-oauth"),
            Some("max")
        )
        .unwrap()
    );
    Config::invalidate_cache();
    let cfg = Config::load();
    assert_eq!(cfg.provider.default_model.as_deref(), Some("claude-opus-5"));
    assert_eq!(
        cfg.provider.anthropic_reasoning_effort.as_deref(),
        Some("max")
    );
    assert_eq!(
        cfg.provider.openai_reasoning_effort.as_deref(),
        Some("high")
    );

    // An effort-less switch leaves the configured effort untouched, and an
    // unchanged model without effort reports no write.
    assert!(
        !Config::set_default_model_with_effort_if_changed(
            Some("claude-opus-5"),
            Some("claude-oauth"),
            None
        )
        .unwrap()
    );
    Config::invalidate_cache();
    let cfg = Config::load();
    assert_eq!(
        cfg.provider.anthropic_reasoning_effort.as_deref(),
        Some("max")
    );

    // An effort-only change (model already saved) still writes the effort.
    assert!(
        !Config::set_default_model_with_effort_if_changed(
            Some("claude-opus-5"),
            Some("claude-oauth"),
            Some("low")
        )
        .unwrap()
    );
    Config::invalidate_cache();
    let cfg = Config::load();
    assert_eq!(
        cfg.provider.anthropic_reasoning_effort.as_deref(),
        Some("low"),
        "an effort-only change must still persist"
    );

    Config::invalidate_cache();
    restore_env_var("JCODE_HOME", prev_home);
    Config::invalidate_cache();
}
