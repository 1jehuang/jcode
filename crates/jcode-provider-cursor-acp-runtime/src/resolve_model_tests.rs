use super::*;

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[test]
fn exact_model_id_wins_and_preserves_settings() {
    let models = ids(&["composer-2.5[fast=true]", "gpt-5.3-codex"]);
    assert_eq!(
        resolve_model(Some("composer-2.5[fast=true]"), &models, None).unwrap(),
        "composer-2.5[fast=true]"
    );
}

#[test]
fn bare_model_resolves_only_one_variant() {
    let models = ids(&["gpt-5.6-sol[reasoning=medium,fast=false]"]);
    assert_eq!(
        resolve_model(Some("gpt-5.6-sol"), &models, None).unwrap(),
        "gpt-5.6-sol[reasoning=medium,fast=false]"
    );
}

#[test]
fn ambiguous_bare_model_is_rejected() {
    let models = ids(&["composer-2.5[fast=true]", "composer-2.5[fast=false]"]);
    let error = resolve_model(Some("composer-2.5"), &models, None).unwrap_err();
    assert!(error.to_string().contains("ambiguous"));
}

#[test]
fn unsupported_model_is_rejected_without_fallback() {
    let models = ids(&["gpt-5.3-codex"]);
    let error = resolve_model(Some("not-advertised"), &models, Some("gpt-5.3-codex")).unwrap_err();
    assert!(error.to_string().contains("does not advertise"));
}

#[test]
fn omitted_model_uses_cursor_current_model() {
    let models = ids(&["gpt-5.3-codex", "composer-2.5[fast=true]"]);
    assert_eq!(
        resolve_model(None, &models, Some("composer-2.5[fast=true]")).unwrap(),
        "composer-2.5[fast=true]"
    );
}

#[test]
fn default_placeholder_means_no_preference() {
    let models = ids(&["gpt-5.3-codex", "composer-2.5[fast=true]"]);
    // Generic switch paths ask for "default"; it must fall back to the
    // current model instead of failing against the live catalog.
    assert_eq!(
        resolve_model(Some("default"), &models, Some("composer-2.5[fast=true]")).unwrap(),
        "composer-2.5[fast=true]"
    );
    // Without a current model it takes the first advertised one.
    assert_eq!(
        resolve_model(Some("DEFAULT"), &models, None).unwrap(),
        "gpt-5.3-codex"
    );
}
