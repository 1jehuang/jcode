use super::*;

#[test]
fn descriptions_keep_todo_assessments_and_strict_schema_semantics() {
    use jcode_provider_core::openai_schema::strict_normalize_schema;
    let todo = crate::tool::todo::TodoTool::new();
    let original = todo.to_definition().input_schema;
    assert_eq!(
        model_definition(&todo, DescriptionConfig::default()).input_schema,
        original
    );
    for level in ["always", "adaptive", "minimal", "never"] {
        let cfg: crate::config::Config = toml::from_str(&format!(
            "[descriptions]\ntitles='never'\ntool_intents='{level}'"
        ))
        .unwrap();
        let schema = model_definition(&todo, cfg.descriptions).input_schema;
        let plan = &schema["properties"]["plan"];
        assert!(plan["properties"].get("title").is_none());
        assert_eq!(plan["required"], original["properties"]["plan"]["required"]);
        assert!(plan["properties"]["user_intention"].is_object());
        assert_eq!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "intent"),
            level == "always"
        );
        let strict = strict_normalize_schema(&schema);
        let intent = &strict["properties"]["intent"];
        assert_eq!(intent.is_object(), level != "never");
        if matches!(level, "adaptive" | "minimal") {
            assert!(intent.to_string().contains("null"));
        }
    }
}

#[test]
fn descriptions_default_is_silent_and_each_level_is_distinct() {
    let mut prompt = String::new();
    append_description_policy(&mut prompt, Default::default());
    assert!(prompt.is_empty());
    for key in ["titles", "tool_intents", "intermediate_explanations"] {
        let mut seen = std::collections::HashSet::new();
        for level in ["always", "adaptive", "minimal", "never"] {
            let config = toml::from_str(&format!("{key} = '{level}'")).unwrap();
            prompt.clear();
            append_description_policy(&mut prompt, config);
            assert_eq!(prompt.trim().lines().count(), 1);
            assert!(seen.insert(prompt.clone()));
        }
    }
}
