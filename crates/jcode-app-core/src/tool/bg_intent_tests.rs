use super::*;

#[test]
fn descriptions_bg_accepts_omitted_or_null_intent_only_when_optional() {
    let config = toml::from_str("tool_intents = 'minimal'").unwrap();
    for input in [
        json!({"action":"list"}),
        json!({"action":"list","intent":null}),
    ] {
        assert!(parse_bg_input(input.clone(), Default::default()).is_err());
        let params = parse_bg_input(input, config).unwrap();
        assert_eq!(resolve_action(&params).unwrap(), "list");
    }
    assert!(parse_bg_input(json!({"action":"list","intent":" "}), config).is_err());
}

#[test]
fn bg_intent_is_required_and_nonblank() {
    for action in [
        "list",
        "status",
        "output",
        "tail",
        "cancel",
        "cleanup",
        "watch",
        "delivery",
        "subscribe",
        "wait",
    ] {
        assert!(serde_json::from_value::<BgInput>(json!({"action": action})).is_err());
        for intent in [
            Value::Null,
            json!(""),
            json!(" \t\n"),
            json!("\u{2003}"),
            json!(7),
            json!(false),
            json!([]),
            json!({}),
        ] {
            assert!(
                serde_json::from_value::<BgInput>(json!({"action": action, "intent": intent}))
                    .is_err(),
                "accepted invalid intent for {action}"
            );
        }
        let params: BgInput = serde_json::from_value(
            json!({"action": action, "intent": " Inspect background work "}),
        )
        .unwrap();
        assert_eq!(resolve_action(&params).unwrap(), action);
    }
}
