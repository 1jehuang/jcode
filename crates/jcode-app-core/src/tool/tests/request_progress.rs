use super::{MockProvider, Registry};
use crate::tool::request_progress::{advertise, estimate, strip};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn request_progress_preserves_provider_dialects() {
    use jcode_provider_core::openai_schema::{openai_compatible_schema, schema_supports_strict};
    let registry = Registry::new(Arc::new(MockProvider)).await;
    let mut extended = Vec::new();
    for mut def in registry.definitions(None).await {
        let original = def.input_schema.clone();
        advertise(&mut def);
        if def.input_schema["properties"].get("progress_pct").is_none() {
            assert_eq!(def.input_schema, original);
            continue;
        }
        extended.push(def.name);
        assert_eq!(def.input_schema["required"], original["required"]);
        let strict = |schema| schema_supports_strict(&openai_compatible_schema(schema));
        assert_eq!(strict(&original), strict(&def.input_schema));
        for spec in jcode_schema_dialect::registry::ALL {
            let normalized = jcode_schema_dialect::dialect::apply(&def.input_schema, spec);
            assert!(
                jcode_schema_dialect::must_not_contain_unsupported_constructs(&normalized, spec)
                    .is_empty(),
                "{}",
                spec.id
            );
            assert!(
                jcode_schema_dialect::must_preserve_meaning(&def.input_schema, &normalized)
                    .is_empty(),
                "{}",
                spec.id
            );
        }
    }
    assert!(extended.iter().any(|name| name == "todo"));
    assert!(extended.iter().any(|name| name == "bash"));
}

#[test]
fn request_progress_is_optional_bounded_and_not_forwarded() {
    for bad in [json!(-1), json!(101), json!(0.7), json!("40"), json!(null)] {
        assert_eq!(estimate("read", &json!({"progress_pct":bad})), None);
    }
    let mut args = json!({"progress_pct":100,"intent":"read docs"});
    assert_eq!(estimate("read", &args), Some(99));
    assert_eq!(estimate("mcp__test__read", &args), None);
    strip("mcp__test__read", &mut args);
    assert_eq!(args["progress_pct"], 100);
    strip("read", &mut args);
    assert_eq!(args, json!({"intent":"read docs"}));
    assert_eq!(estimate("read", &args), None);
}
