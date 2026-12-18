//! Runtime image-input capability overrides.
//!
//! Static capability knowledge (`Provider::supports_image_input`) can be wrong
//! for direct OpenAI-compatible endpoints: the default there is optimistic
//! (any `/v1/chat/completions` server "might" accept `image_url` parts), and a
//! text-only model behind such an endpoint advertises image support it does not
//! have. When that happens the request fails with a modality error only after
//! the image is already in the request, and every later request repeats the
//! failure because the stale `true` answer keeps the images flowing.
//!
//! This module records per `(runtime-scoped provider key, model)` that the
//! endpoint *actually* rejected image input, with a TTL. The key is the
//! concrete runtime identity (e.g. `openrouter::profile:<id>`) where the
//! provider slot multiplexes several endpoints, so a rejection on one endpoint
//! never suppresses images for another endpoint serving the same model name.
//! `MultiProvider::supports_image_input` consults the override first, so:
//!
//! - `complete_with_failover` replaces image blocks with text markers for the
//!   very next request (the existing #755 filter), and
//! - turn loops stop attaching new tool-result/generated images while the
//!   override is fresh.
//!
//! The override is scoped to the model: switching to a vision-capable model on
//! the same endpoint clears the penalty (and a manual `/model` switch clears
//! every entry for the runtime anyway via `clear_image_input_overrides_for_provider`).
//!
//! Unlike `ACCOUNT_RUNTIME_UNAVAILABLE_PROVIDERS`, these entries never steer
//! provider failover: the endpoint is healthy, only the image modality is
//! unsupported, so we degrade the request instead of switching providers.
//!
//! The OpenAI-compatible runtime surfaces HTTP errors asynchronously inside the
//! response stream (the stream handle is returned before the request is sent),
//! so the streaming retry loop also consults this module: when a request that
//! carried `image_url` parts fails with a modality error, the retry loop can
//! rewrite the request JSON (`filter_image_url_parts_from_request`) and replay
//! the same request once instead of failing the turn.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

/// How long a recorded "this model rejected images" observation stays
/// authoritative. Long enough to cover a long session, short enough that a
/// server-side upgrade (or a wrongly classified error) heals itself.
const IMAGE_INPUT_OVERRIDE_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone)]
struct ImageInputRejection {
    recorded_at: Instant,
    #[allow(dead_code)] // kept for parity with other runtime records; useful in future dumps
    observed_at: SystemTime,
    #[allow(dead_code)] // debug aid when inspecting why a request was filtered
    matched: String,
}

static IMAGE_INPUT_REJECTIONS: LazyLock<RwLock<HashMap<String, ImageInputRejection>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Error fragments that mean "this model/endpoint cannot accept image input".
///
/// Kept deliberately narrow: generic schema errors (e.g. a missing tool field)
/// must not be treated as a modality problem. All needles are matched
/// case-insensitively against the full error text.
const IMAGE_REJECTION_NEEDLES: &[&str] = &[
    // Anthropic-style
    "does not support image",
    "images are not supported",
    "image input is not supported",
    "unsupported content type: image",
    "does not accept image",
    "cannot process images",
    "no image support",
    // OpenAI / OpenAI-compatible style
    "does not support image input",
    "image input not supported",
    "not support image_url",
    "invalid content type: image_url",
    "unsupported content type: image_url",
    "image_url is not supported",
    "image content is not supported",
    "not multimodal",
    "is not multimodal",
    "does not support multimodal",
    // Gateway-style (observed live on a corporate OpenAI-compatible gateway:
    // `multimodal_processing_failed` / "Multimodal not supported for model: ...").
    // The word-boundary shapes are kept distinct from `modality not supported`
    // so generic modality errors on other endpoints still need their own needle.
    // The bare `multimodal processing failed` code is deliberately NOT a needle:
    // vision-capable gateways reuse it for per-image failures (undecodable or
    // over-limit pixels), so only an explicit capability statement such as
    // "multimodal not supported" may disable image input for the model.
    "multimodal not supported",
    "multimodal is not supported",
    "text-only model",
    "only supports text",
    "only supports text input",
    "image is not a supported modality",
    "modality not supported",
    "unsupported modality",
    "input modalities",
];

/// True when `error_text` looks like the endpoint rejected image input.
pub fn error_indicates_image_rejection(error_text: &str) -> bool {
    let lower = error_text.to_ascii_lowercase();
    IMAGE_REJECTION_NEEDLES
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Record that `model` on `provider_key` rejected image input.
///
/// `provider_key` must already be runtime-scoped, because the same provider
/// slot can serve different accounts with different capabilities: pass the
/// concrete profile/endpoint identity (e.g. `openrouter::profile:<id>` or
/// `openrouter::endpoint:<url>`), not the bare slot key, when the caller knows
/// it. Two OpenAI-compatible profiles sharing a model name must not share a
/// rejection record: a text-only endpoint's rejection would otherwise make a
/// vision-capable endpoint omit valid images for the TTL window. Pass `None`
/// only when the caller genuinely cannot determine a concrete endpoint
/// identity; the record is then kept under the un-scoped key so lookups that
/// use the same key shape still find it.
pub fn record_image_input_rejection(provider_key: Option<&str>, model: &str, error_text: &str) {
    // Trim whitespace but preserve the exact model id. Direct endpoints can
    // serve distinct case-sensitive ids, so `model-a` must not disable images
    // for a separate vision-capable `Model-A`.
    let model = model.trim();
    if model.is_empty() {
        return;
    }
    let Some(provider_key) = provider_key.map(str::trim).filter(|k| !k.is_empty()) else {
        return;
    };
    let matched = IMAGE_REJECTION_NEEDLES
        .iter()
        .find(|needle| error_text.to_ascii_lowercase().contains(*needle))
        .map(|needle| needle.to_string())
        .unwrap_or_else(|| "unclassified".to_string());
    let entry_key = format!("{provider_key}::{model}");
    if let Ok(mut rejections) = IMAGE_INPUT_REJECTIONS.write() {
        rejections.insert(
            entry_key,
            ImageInputRejection {
                recorded_at: Instant::now(),
                observed_at: SystemTime::now(),
                matched: matched.clone(),
            },
        );
    }
    jcode_logging::info(&format!(
        "Recorded image-input rejection for {provider_key}/{model} (matched: {}). \
         Outbound images will be filtered to text markers until the model changes.",
        matched
    ));
}

/// True when a fresh "rejected image input" record exists for `model` on
/// `provider_key`. Expired entries are dropped on read.
pub fn image_input_rejected(provider_key: &str, model: &str) -> bool {
    let model = model.trim();
    if model.is_empty() || provider_key.trim().is_empty() {
        return false;
    }
    let entry_key = format!("{provider_key}::{model}");
    let Ok(mut rejections) = IMAGE_INPUT_REJECTIONS.write() else {
        return false;
    };
    match rejections.get(&entry_key) {
        Some(entry) if entry.recorded_at.elapsed() <= IMAGE_INPUT_OVERRIDE_TTL => true,
        Some(_) => {
            rejections.remove(&entry_key);
            false
        }
        None => false,
    }
}

/// Drop every override for `provider_key` (called when the model is switched
/// on that runtime, so a fresh model gets a fresh capability answer).
pub fn clear_image_input_overrides_for_provider(provider_key: &str) {
    let prefix = format!("{provider_key}::");
    // Collect first, then log and mutate outside the map so the shared lock is
    // never held across a log write (a slow logger would block other sessions'
    // image-capability checks).
    let keys: Vec<String> = match IMAGE_INPUT_REJECTIONS.read() {
        Ok(rejections) => rejections
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect(),
        Err(_) => return,
    };
    if keys.is_empty() {
        return;
    }
    jcode_logging::info(&format!(
        "Cleared image-input rejection overrides for {provider_key} ({} record(s): {})",
        keys.len(),
        keys.join(", ")
    ));
    if let Ok(mut rejections) = IMAGE_INPUT_REJECTIONS.write() {
        // Remove only the exact keys observed above. A blanket prefix retain
        // would also drop a rejection recorded by a concurrent image-bearing
        // request between the read and this write, sending images back to a
        // model that just rejected them.
        for key in keys {
            rejections.remove(&key);
        }
    }
}

/// Drop the override for exactly `model` on `provider_key`.
///
/// Rejection records are scoped to the model that earned them, so a switch on
/// one session's model must not erase another model's (or another session's)
/// record on the same runtime. Callers that cannot know the affected model
/// should use [`clear_image_input_overrides_for_provider`] instead.
pub fn clear_image_input_override_for_model(provider_key: &str, model: &str) {
    let model = model.trim();
    if model.is_empty() || provider_key.trim().is_empty() {
        return;
    }
    let entry_key = format!("{provider_key}::{model}");
    let removed = IMAGE_INPUT_REJECTIONS
        .write()
        .ok()
        .and_then(|mut rejections| rejections.remove(&entry_key));
    if removed.is_some() {
        jcode_logging::info(&format!(
            "Cleared image-input rejection override for {provider_key}/{model}"
        ));
    }
}

/// True when a serialized request body carries image content parts: the
/// chat-completions wire shape (`messages[].content[].type == "image_url"`)
/// or the Responses wire shape (`input[].content[].type == "input_image"`,
/// used by the Azure Responses route and the opencode-go Responses route).
pub fn request_contains_image_url_parts(request: &serde_json::Value) -> bool {
    request
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|messages| {
            messages.iter().any(|message| {
                message
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(|parts| {
                        parts.iter().any(|part| {
                            part.get("type").and_then(|t| t.as_str()) == Some("image_url")
                        })
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
        || request
            .get("input")
            .and_then(|i| i.as_array())
            .map(|items| {
                items.iter().any(|item| {
                    item.get("content")
                        .and_then(|c| c.as_array())
                        .map(|parts| {
                            parts.iter().any(|part| {
                                part.get("type").and_then(|t| t.as_str()) == Some("input_image")
                            })
                        })
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
}

/// Replace every image content part in a serialized request body with a text
/// marker describing the omitted image. Handles both wire shapes:
/// chat-completions `messages[].content[].type == "image_url"` (nested
/// `image_url.url` data URL) and Responses `input[].content[].type ==
/// "input_image"` (plain-string `image_url` data URL). Returns a new request
/// value; the input is untouched. Non-array message content (plain strings)
/// carries no images, so it is preserved as-is.
pub fn filter_image_url_parts_from_request(request: &serde_json::Value) -> serde_json::Value {
    let mut filtered = request.clone();
    // Chat-completions shape.
    if let Some(messages) = filtered.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for message in messages.iter_mut() {
            let Some(parts) = message.get_mut("content").and_then(|c| c.as_array_mut()) else {
                continue;
            };
            for part in parts.iter_mut() {
                if part.get("type").and_then(|t| t.as_str()) != Some("image_url") {
                    continue;
                }
                // Keep the media type in the marker so the model still knows what
                // kind of image was omitted; the pixel data itself is dropped.
                let media_type = part
                    .get("image_url")
                    .and_then(|iu| iu.get("url"))
                    .and_then(|u| u.as_str())
                    .and_then(|url| url.strip_prefix("data:"))
                    .and_then(|rest| rest.split(';').next())
                    .unwrap_or("unknown");
                *part = serde_json::json!({
                    "type": "text",
                    "text": format!(
                        "[Image omitted: this model does not support image input; media_type={media_type}]"
                    )
                });
            }
        }
    }
    // Responses shape (Azure Responses route, opencode-go Responses route):
    // `input[].content[].type == "input_image"` with a plain-string
    // `image_url` data URL. The replacement keeps the Responses content-part
    // vocabulary (`input_text`) so the endpoint accepts the rewritten item.
    if let Some(items) = filtered.get_mut("input").and_then(|i| i.as_array_mut()) {
        for item in items.iter_mut() {
            let Some(parts) = item.get_mut("content").and_then(|c| c.as_array_mut()) else {
                continue;
            };
            for part in parts.iter_mut() {
                if part.get("type").and_then(|t| t.as_str()) != Some("input_image") {
                    continue;
                }
                let media_type = part
                    .get("image_url")
                    .and_then(|u| u.as_str())
                    .and_then(|url| url.strip_prefix("data:"))
                    .and_then(|rest| rest.split(';').next())
                    .unwrap_or("unknown");
                *part = serde_json::json!({
                    "type": "input_text",
                    "text": format!(
                        "[Image omitted: this model does not support image input; media_type={media_type}]"
                    )
                });
            }
        }
    }
    filtered
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn unique_provider() -> String {
        format!(
            "test-provider-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    #[test]
    fn clear_preserves_rejections_recorded_concurrently() {
        // A model switch collects the keys under the read lock, then logs,
        // then takes the write lock. If an image-bearing request records a
        // rejection in that window, the clear must not drop it: the blanket
        // prefix retain used to delete it, sending images back to a model that
        // just rejected them.
        let provider = unique_provider();
        record_image_input_rejection(
            Some(&provider),
            "old-model",
            "model does not support image input",
        );

        // Simulate the race window: snapshot what the clear would collect,
        // have the concurrent request land, then run the clear's removal.
        let prefix = format!("{provider}::");
        let keys: Vec<String> = IMAGE_INPUT_REJECTIONS
            .read()
            .unwrap()
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect();
        record_image_input_rejection(
            Some(&provider),
            "new-model",
            "model does not support image input",
        );
        if let Ok(mut rejections) = IMAGE_INPUT_REJECTIONS.write() {
            for key in &keys {
                rejections.remove(key);
            }
        }

        // The pre-switch record is gone, the concurrent record survives.
        assert!(!image_input_rejected(&provider, "old-model"));
        assert!(image_input_rejected(&provider, "new-model"));
        clear_image_input_overrides_for_provider(&provider);
        assert!(!image_input_rejected(&provider, "new-model"));
    }

    #[test]
    fn modality_errors_are_classified() {
        assert!(error_indicates_image_rejection(
            "Error: model does not support image input"
        ));
        assert!(error_indicates_image_rejection(
            "400: this is a text-only model"
        ));
        assert!(error_indicates_image_rejection(
            "Request failed: image_url is not supported by this model"
        ));
        assert!(error_indicates_image_rejection(
            "Invalid request: unsupported modality: image"
        ));
        assert!(error_indicates_image_rejection(
            "model is not multimodal, cannot accept image parts"
        ));
        assert!(error_indicates_image_rejection(
            "model does not support multimodal requests"
        ));
        // Live shape observed from a corporate OpenAI-compatible gateway:
        // HTTP 400, code `multimodal_processing_failed`, message
        // "Multimodal processing failed: Multimodal not supported for model: ...".
        // Must classify, otherwise the self-heal replay never fires there.
        assert!(error_indicates_image_rejection(
            "Multimodal processing failed: Multimodal not supported for model: revolut-ltd/glm-5-2-nvfp4"
        ));
        assert!(error_indicates_image_rejection(
            "status: 400 Bad Request\n  response: {\"error\":{\"type\":\"Bad Request\",\"code\":\"multimodal_processing_failed\",\"message\":\"Multimodal not supported for model: x\"}}"
        ));
        // A bare `multimodal_processing_failed` without a capability statement
        // means THIS image could not be processed (decode failure, size limit),
        // not that the model rejects images: a vision-capable gateway sends it
        // for a single bad pixel blob, and suppressing images for the whole
        // TTL window would drop every later valid image.
        assert!(!error_indicates_image_rejection(
            "Multimodal processing failed"
        ));
        assert!(!error_indicates_image_rejection(
            "status: 400 Bad Request\n  response: {\"error\":{\"type\":\"Bad Request\",\"code\":\"multimodal_processing_failed\",\"message\":\"Multimodal processing failed\"}}"
        ));
    }

    #[test]
    fn unrelated_errors_are_not_classified() {
        assert!(!error_indicates_image_rejection("rate limit exceeded"));
        assert!(!error_indicates_image_rejection(
            "tool_use ids were found without tool_result"
        ));
        assert!(!error_indicates_image_rejection(
            "max_tokens must be greater than 0"
        ));
        // Positive-sounding multimodal text must not flip a request to the
        // text-only path.
        assert!(!error_indicates_image_rejection(
            "gpt-4o is multimodal and can see images"
        ));
        assert!(!error_indicates_image_rejection(""));
    }

    #[test]
    fn rejection_roundtrip_and_clear() {
        let provider = unique_provider();
        assert!(!image_input_rejected(&provider, "text-model"));

        record_image_input_rejection(
            Some(&provider),
            "text-model",
            "does not support image input",
        );
        assert!(image_input_rejected(&provider, "text-model"));
        // Scoped per model.
        assert!(!image_input_rejected(&provider, "other-model"));

        // Whitespace is trimmed, but model ids stay case-sensitive.
        record_image_input_rejection(
            Some(&provider),
            "  model-a  ",
            "does not support image input",
        );
        assert!(image_input_rejected(&provider, "model-a"));
        assert!(!image_input_rejected(&provider, "Model-A"));

        clear_image_input_overrides_for_provider(&provider);
        assert!(!image_input_rejected(&provider, "text-model"));
        assert!(!image_input_rejected(&provider, "model-a"));
    }

    #[test]
    fn model_scoped_clear_only_drops_that_model() {
        let provider = unique_provider();
        record_image_input_rejection(
            Some(&provider),
            "switched-model",
            "does not support image input",
        );
        record_image_input_rejection(
            Some(&provider),
            "other-model",
            "does not support image input",
        );

        clear_image_input_override_for_model(&provider, "switched-model");

        assert!(!image_input_rejected(&provider, "switched-model"));
        assert!(
            image_input_rejected(&provider, "other-model"),
            "a switch on one model must not erase another model's rejection"
        );

        // Empty inputs are ignored, matching the record/lookup guards.
        clear_image_input_override_for_model(&provider, "  ");
        clear_image_input_override_for_model("", "switched-model");
        assert!(image_input_rejected(&provider, "other-model"));

        clear_image_input_overrides_for_provider(&provider);
        assert!(!image_input_rejected(&provider, "other-model"));
    }

    #[test]
    fn empty_inputs_are_ignored() {
        let provider = unique_provider();
        record_image_input_rejection(Some(&provider), "  ", "does not support image input");
        record_image_input_rejection(None, "model", "does not support image input");
        record_image_input_rejection(Some(""), "model", "does not support image input");
        assert!(!image_input_rejected(&provider, "  "));
        assert!(!image_input_rejected("", "model"));
    }

    #[test]
    fn request_image_url_detection_and_filtering() {
        let request = json!({
            "model": "text-only-test-model",
            "messages": [
                {"role": "system", "content": "you are helpful"},
                {"role": "user", "content": [
                    {"type": "text", "text": "look at this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,Zm9v"}}
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "plain string content"}
            ]
        });
        assert!(request_contains_image_url_parts(&request));

        let filtered = filter_image_url_parts_from_request(&request);
        assert!(!request_contains_image_url_parts(&filtered));
        // Text parts preserved.
        let user_parts = filtered["messages"][1]["content"].as_array().unwrap();
        assert_eq!(user_parts.len(), 2);
        assert_eq!(user_parts[0]["type"], "text");
        assert_eq!(user_parts[0]["text"], "look at this");
        assert_eq!(user_parts[1]["type"], "text");
        let marker = user_parts[1]["text"].as_str().unwrap();
        assert!(marker.contains("[Image omitted:"));
        assert!(marker.contains("media_type=image/png"));
        // String-content messages untouched.
        assert_eq!(
            filtered["messages"][2]["content"],
            json!("plain string content")
        );
        // Original request not mutated.
        assert!(request_contains_image_url_parts(&request));
    }

    #[test]
    fn request_without_images_is_untouched() {
        let request = json!({
            "model": "text-only-test-model",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "hello"}]},
                {"role": "user", "content": "plain string"}
            ]
        });
        assert!(!request_contains_image_url_parts(&request));
        let filtered = filter_image_url_parts_from_request(&request);
        assert_eq!(filtered, request);
    }

    #[test]
    fn responses_input_image_detection_and_filtering() {
        // Azure Responses / opencode-go Responses wire shape: images are
        // `input[].content[].type == "input_image"` with a plain-string
        // `image_url` data URL, not the chat-completions `image_url` object.
        let request = json!({
            "model": "text-only-test-model",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "look at this"},
                    {"type": "input_image", "image_url": "data:image/jpeg;base64,Zm9v"}
                ]},
                {"type": "function_call_output", "call_id": "c1", "output": "plain output"}
            ],
            "stream": true
        });
        assert!(request_contains_image_url_parts(&request));

        let filtered = filter_image_url_parts_from_request(&request);
        assert!(!request_contains_image_url_parts(&filtered));
        // The rewritten part keeps the Responses vocabulary.
        let parts = filtered["input"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "input_text");
        assert_eq!(parts[0]["text"], "look at this");
        assert_eq!(parts[1]["type"], "input_text");
        let marker = parts[1]["text"].as_str().unwrap();
        assert!(marker.contains("[Image omitted:"));
        assert!(marker.contains("media_type=image/jpeg"));
        // Non-message items untouched.
        assert_eq!(filtered["input"][1]["type"], "function_call_output");
        assert_eq!(filtered["input"][1]["output"], "plain output");
        // Original request not mutated.
        assert!(request_contains_image_url_parts(&request));
    }

    #[test]
    fn responses_request_without_images_is_untouched() {
        let request = json!({
            "model": "text-only-test-model",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "hello"}
                ]}
            ]
        });
        assert!(!request_contains_image_url_parts(&request));
        let filtered = filter_image_url_parts_from_request(&request);
        assert_eq!(filtered, request);
    }
}
