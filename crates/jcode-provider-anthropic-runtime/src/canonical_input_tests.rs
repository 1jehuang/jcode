use super::*;

#[test]
fn canonical_payload_preserves_schema_hash_and_nulls() {
    for present in [false, true] {
        let request = ApiRequest {
            model: "fixture-model".into(),
            max_tokens: 100,
            system: present.then(|| jcode_provider_anthropic::ApiSystem::Blocks(vec![])),
            messages: vec![ApiMessage {
                role: "user".into(),
                content: vec![ApiContentBlock::Text {
                    text: "hello 雪".into(),
                    cache_control: None,
                }],
            }],
            tools: present.then(Vec::new),
            metadata: None,
            thinking: None,
            output_config: None,
            temperature: Some(0.5),
            service_tier: None,
            stream: true,
        };
        let messages = serde_json::to_value(&request.messages).unwrap();
        let system = request
            .system
            .as_ref()
            .map(|v| serde_json::to_value(v).unwrap());
        let tools = request
            .tools
            .as_ref()
            .map(|v| serde_json::to_value(v).unwrap());
        let legacy = json!({"model": request.model, "max_tokens": request.max_tokens,
            "system": system, "messages": messages, "tools": tools,
            "thinking": request.thinking, "output_config": request.output_config,
            "temperature": request.temperature});
        let payload = anthropic_canonical_payload(&request);
        assert_eq!(payload, legacy);
        assert_eq!(
            serde_json::to_vec(&payload).unwrap(),
            serde_json::to_vec(&legacy).unwrap()
        );
        assert_eq!(
            jcode_provider_core::fingerprint::stable_hash_json(&payload),
            jcode_provider_core::fingerprint::stable_hash_json(&legacy)
        );
        assert_eq!(payload["messages"].as_array().unwrap().len(), 1);
        assert_eq!(payload["system"].is_null(), !present);
        assert_eq!(payload["tools"].is_null(), !present);
        assert_eq!(request.tools.as_ref().map(Vec::len), present.then_some(0));
        assert_eq!(payload.as_object().unwrap().len(), 8);
    }
}
