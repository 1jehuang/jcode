#[test]
fn unsupported_client_individual_tier_points_to_antigravity() {
    // Shape observed live from cloudcode-pa on 2026-11-21.
    let res: super::LoadCodeAssistResponse = serde_json::from_value(serde_json::json!({
        "allowedTiers": [{"id": "standard-tier", "isDefault": true}],
        "ineligibleTiers": [{
            "reasonCode": "UNSUPPORTED_CLIENT",
            "reasonMessage": "This client is no longer supported.",
            "tierId": "free-tier"
        }]
    }))
    .unwrap();
    let err = super::retired_individual_tier_error(&res, false)
        .expect("retired tier detected")
        .to_string();
    assert!(err.contains("no longer supported"));
    assert!(err.contains("--provider antigravity"));
    assert!(super::retired_individual_tier_error(&res, true).is_none());

    let onboarded: super::LoadCodeAssistResponse = serde_json::from_value(
        serde_json::json!({"currentTier": {"id": "standard-tier"}, "ineligibleTiers": [{"reasonCode": "UNSUPPORTED_CLIENT"}]}),
    )
    .unwrap();
    assert!(super::retired_individual_tier_error(&onboarded, false).is_none());
}

#[test]
fn resolved_model_only_uses_returned_model_version() {
    use jcode_message_types::StreamEvent;
    let response: super::CodeAssistGenerateResponse = serde_json::from_value(
        serde_json::json!({"response": {"modelVersion": "gemini-actual-001"}}),
    )
    .unwrap();
    assert!(matches!(response.resolved_model_event(),
        Some(StreamEvent::ResolvedModel { model }) if model == "gemini-actual-001"));
    for value in [
        serde_json::json!({}),
        serde_json::json!({"response": {}}),
        serde_json::json!({"response": {"model": "request-alias"}}),
        serde_json::json!({"response": {"modelVersion": null}}),
        serde_json::json!({"response": {"modelVersion": " "}}),
    ] {
        let response: super::CodeAssistGenerateResponse = serde_json::from_value(value).unwrap();
        assert!(response.resolved_model_event().is_none());
    }
}

use super::*;
use serde_json::json;

#[test]
fn generate_content_preserves_video_bytes_on_replay_and_recovery() {
    let messages = [Message::user_with_images(
        "Compare these",
        vec![
            ("image/png".into(), "aW1n".into()),
            ("video/webm".into(), "+/8=".into()),
        ],
    )];
    let expected = json!([{"role":"user", "parts":[
        {"inlineData":{"mimeType":"image/png", "data":"aW1n"}},
        {"inlineData":{"mimeType":"video/webm", "data":"+/8="}},
        {"text":"Compare these"}
    ]}]);
    for contents in [
        build_contents(&messages),
        build_contents_with_signature_policy(&messages, SignaturePolicy::DowngradeToolCallsToText),
    ] {
        assert_eq!(serde_json::to_value(contents).unwrap(), expected);
    }
}

#[test]
fn video_mime_aliases_match_gemini_container_names_on_both_transports() {
    for (local, wire) in [
        ("video/quicktime", "video/mov"),
        ("video/x-msvideo", "video/avi"),
        ("video/x-ms-wmv", "video/wmv"),
    ] {
        let messages = [Message::user_with_images(
            "",
            vec![(local.into(), "+/8=".into())],
        )];
        let contents = build_contents(&messages);
        let inline = contents[0].parts[0].inline_data.as_ref().unwrap();
        assert_eq!(inline.mime_type, wire);
        assert_eq!(inline.data, "+/8=");
        assert_eq!(
            interactions::build_interaction_steps(&messages)[0]["content"][0],
            json!({"type": "video", "mime_type": wire, "data": "+/8="})
        );
    }
}

#[test]
fn response_usage_counts_tool_use_prompts_without_inventing_input() {
    for (metadata, expected) in [
        (json!({}), None),
        (json!({"totalTokenCount": 99}), None),
        (
            json!({"promptTokenCount": null, "toolUsePromptTokenCount": null}),
            None,
        ),
        (json!({"promptTokenCount": 0}), Some(0)),
        (json!({"toolUsePromptTokenCount": 0}), Some(0)),
        (json!({"promptTokenCount": 10}), Some(10)),
        (json!({"toolUsePromptTokenCount": 90}), Some(90)),
        (
            json!({"promptTokenCount": 10, "toolUsePromptTokenCount": 90, "cachedContentTokenCount": 4}),
            Some(100),
        ),
        (
            json!({"promptTokenCount": u64::MAX, "toolUsePromptTokenCount": 1}),
            Some(u64::MAX),
        ),
    ] {
        let response: VertexGenerateContentResponse = serde_json::from_value(json!({
            "usageMetadata": metadata
        }))
        .unwrap();
        let usage = response.usage_metadata.unwrap();
        assert_eq!(usage.input_token_count(), expected, "{metadata}");
        assert_eq!(
            usage.cached_content_token_count,
            metadata["cachedContentTokenCount"].as_u64()
        );
    }
}

#[test]
fn response_usage_counts_thinking_without_inventing_output() {
    for (metadata, expected) in [
        (json!({"thoughtsTokenCount": 13}), Some(13)),
        (
            json!({"candidatesTokenCount": 7, "thoughtsTokenCount": 13}),
            Some(20),
        ),
        (json!({"candidatesTokenCount": 7}), Some(7)),
        (json!({}), None),
        (
            json!({"candidatesTokenCount": null, "thoughtsTokenCount": null}),
            None,
        ),
        (json!({"thoughtsTokenCount": 0}), Some(0)),
        (json!({"candidatesTokenCount": 0}), Some(0)),
        (
            json!({"candidatesTokenCount": 0, "thoughtsTokenCount": 0}),
            Some(0),
        ),
        (
            json!({"candidatesTokenCount": u64::MAX, "thoughtsTokenCount": 1}),
            Some(u64::MAX),
        ),
        (
            json!({"promptTokenCount": 10, "totalTokenCount": 100, "toolUsePromptTokenCount": 90}),
            None,
        ),
        (
            json!({"candidatesTokenCount": 7, "thoughtsTokenCount": 13, "totalTokenCount": 120, "toolUsePromptTokenCount": 90}),
            Some(20),
        ),
    ] {
        let response: VertexGenerateContentResponse = serde_json::from_value(json!({
            "usageMetadata": metadata
        }))
        .unwrap();
        assert_eq!(
            response.usage_metadata.unwrap().output_token_count(),
            expected,
            "{metadata}"
        );
    }
    let response: VertexGenerateContentResponse = serde_json::from_value(json!({})).unwrap();
    assert!(response.usage_metadata.is_none());
}

#[test]
fn compatible_schema_strips_nested_property_names() {
    let schema = json!({
        "type": "object",
        "properties": {
            "data": {
                "type": "object",
                "propertyNames": { "type": "string" },
                "additionalProperties": { "type": "string" }
            }
        }
    });
    let out = gemini_compatible_schema(&schema);
    assert!(out["properties"]["data"].get("propertyNames").is_none());
    // Existing Gemini normalization still drops additionalProperties.
    assert!(
        out["properties"]["data"]
            .get("additionalProperties")
            .is_none()
    );
}

#[test]
fn fallback_models_skip_current_model() {
    assert_eq!(
        gemini_fallback_models("gemini-2.5-flash"),
        vec![
            "gemini-pro-latest",
            "gemini-3.1-pro-preview",
            "gemini-3-pro-preview",
            "gemini-2.5-pro",
            "gemini-3-flash-preview",
            "gemini-2.0-flash",
        ]
    );
}

#[test]
fn extract_gemini_model_ids_discovers_nested_models() {
    let response = json!({
        "routing": {
            "manual": {
                "models": [
                    {"id": "gemini-3-pro-preview"},
                    {"name": "gemini-3.1-pro-preview"}
                ]
            },
            "auto": ["gemini-3-flash-preview", "not-a-model"]
        }
    });

    assert_eq!(
        extract_gemini_model_ids(&response),
        vec![
            "gemini-3.1-pro-preview".to_string(),
            "gemini-3-pro-preview".to_string(),
            "gemini-3-flash-preview".to_string(),
        ]
    );
}

#[test]
fn candidate_content_decodes_without_role() {
    // Antigravity/Cloud Code Gemini-3 responses occasionally omit `role` on
    // a candidate's `content` (and sometimes `parts` entirely). The whole
    // generateContent decode used to fail with "missing field `role`",
    // which aborted the turn; assert the response now decodes and the
    // function call survives.
    let raw = json!({
        "response": {
            "candidates": [{
                "content": {
                    "parts": [{
                        "functionCall": {"name": "read", "args": {"file_path": "/tmp/x"}},
                        "thoughtSignature": "SIG_XYZ"
                    }]
                },
                "finishReason": "STOP"
            }]
        }
    })
    .to_string();

    let decoded: CodeAssistGenerateResponse =
        serde_json::from_str(&raw).expect("decode response with role-less content");
    let candidates = decoded.response.unwrap().candidates.unwrap();
    let part = &candidates[0].content.as_ref().unwrap().parts[0];
    assert_eq!(part.function_call.as_ref().unwrap().name, "read");
    assert_eq!(part.thought_signature.as_deref(), Some("SIG_XYZ"));
}

#[test]
fn candidate_content_decodes_without_parts() {
    // A bare `content: {}` (no `role`, no `parts`) must not abort the decode.
    let raw = json!({
        "response": {
            "candidates": [{ "content": {}, "finishReason": "STOP" }]
        }
    })
    .to_string();

    let decoded: CodeAssistGenerateResponse =
        serde_json::from_str(&raw).expect("decode response with empty content");
    let content = decoded.response.unwrap().candidates.unwrap()[0]
        .content
        .clone()
        .unwrap();
    assert!(content.role.is_empty());
    assert!(content.parts.is_empty());
}
