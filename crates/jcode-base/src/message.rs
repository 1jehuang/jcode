use crate::logging;
use base64::Engine as _;
use jcode_background_types::{
    BackgroundTaskCompleted, BackgroundTaskProgressEvent, BackgroundTaskStatus,
};
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

pub use jcode_message_types::{
    CacheControl, CacheWriteTtls, ConnectionPhase, ContentBlock, InputShellResult, Message, Role,
    SharedContent, StreamEvent, TOOL_OUTPUT_MISSING_TEXT, ToolCall, ToolDefinition,
    cache_relevant_message_hashes, cache_relevant_message_value, cache_relevant_messages,
    ends_with_fresh_user_turn, extend_stable_hash, messages_with_dynamic_system_context,
    provider_native, replace_text_suffix, sanitize_tool_id, stable_message_hash,
};

mod notifications;
pub mod video;

pub use notifications::{
    ParsedBackgroundTaskNotification, ParsedBackgroundTaskProgressNotification,
    ParsedBackgroundTaskStartedNotification, background_task_display_label,
    background_task_status_notice, format_background_task_notification_markdown,
    format_background_task_progress_markdown, format_background_task_stalled_markdown,
    format_input_shell_result_markdown, format_model_refresh_progress_markdown,
    input_shell_status_notice, parse_background_task_notification_markdown,
    parse_background_task_progress_notification_markdown,
    parse_background_task_started_notification_markdown, strip_ansi_escape_sequences,
};

pub use jcode_session_types::transcript::hosted_swarm_wait_outcome;

/// For old relays without typed delivery metadata only. New deliveries retain
/// their source independently of the provider-facing user role.
pub fn legacy_display_role(text: &str) -> Option<crate::session::StoredDisplayRole> {
    jcode_session_types::transcript::legacy_display_role(text).or_else(|| {
        crate::todo::is_auto_poke_message(text).then_some(crate::session::StoredDisplayRole::System)
    })
}

/// Legacy persisted wakes can retain the provider's user role even though
/// their display role is a background notification, never a human prompt.
pub fn is_background_task_notification_content(content: &str) -> bool {
    let trimmed = content.trim_start();
    if trimmed.starts_with("🐝 **Swarm await finished**")
        || hosted_swarm_wait_outcome(trimmed).is_some()
    {
        return true;
    }
    // Both parsers anchor on a `**Background task` header. Bail out before
    // they normalize (allocate a full copy of) every message on every frame.
    if !trimmed.starts_with("**Background task") {
        return false;
    }
    parse_background_task_notification_markdown(content).is_some()
        || parse_background_task_progress_notification_markdown(content).is_some()
}

fn compile_static_regex(pattern: &str) -> Option<Regex> {
    match Regex::new(pattern) {
        Ok(regex) => Some(regex),
        Err(err) => {
            logging::error(&format!("failed to compile static message regex: {err}"));
            eprintln!("jcode: failed to compile static regex: {err}");
            None
        }
    }
}

fn compile_static_regexes(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|pattern| compile_static_regex(pattern))
        .collect()
}

fn replace_redaction_matches(text: &mut String, pattern: &Regex, replacement: &str) {
    // Regex already returns a borrowed value when there are no matches. Keep
    // the existing allocation instead of turning that borrow into a full copy
    // for every pattern in the redaction pipeline.
    if let std::borrow::Cow::Owned(replaced) = pattern.replace_all(text.as_str(), replacement) {
        *text = replaced;
    }
}

/// Redact secrets from a short one-line preview of user or agent text, such as
/// a swarm member's status detail or task label.
///
/// Previews differ from persisted tool output in two ways that defeat
/// [`redact_secrets`] alone: whitespace is collapsed, so a `KEY=value`
/// assignment is no longer at the start of a line, and the text is truncated,
/// so a token may be cut below the length the strict patterns require.
pub fn redact_preview_secrets(text: &str) -> String {
    static INLINE_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    static PARTIAL_TOKEN_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();

    let mut redacted = text.to_string();
    let inline = INLINE_PATTERNS.get_or_init(|| {
        compile_static_regexes(&[
            // `DB_PASSWORD=...`, `api-key: ...`, `token = "..."` anywhere in the line.
            // The name must end in the keyword, so prose such as
            // `tokenizer: ...` is left alone.
            r#"(?i)\b([A-Za-z0-9_.-]*(?:api[_-]?key|token|secret|password|passwd|pwd|credentials?|cookie)\s*[:=]\s*)(?:"[^"]*"?|'[^']*'?|[^\s,;]+)"#,
            r"(?i)\b(authorization\s*[:=]\s*(?:bearer\s+|basic\s+)?)[^\s,;]+",
            // Credentials embedded in a URL: scheme://user:secret@host
            r"([a-zA-Z][a-zA-Z0-9+.-]*://[^\s/:@]+:)[^\s/@]+@",
        ])
    });
    for (index, re) in inline.iter().enumerate() {
        let replacement = if index == 2 {
            "${1}[REDACTED_SECRET]@"
        } else {
            "${1}[REDACTED_SECRET]"
        };
        replace_redaction_matches(&mut redacted, re, replacement);
    }
    // `redact_secrets` treats a known `KEY=` at line start as owning the rest
    // of the line, which is right for env files but would erase the request
    // that follows an inline credential. End the line after each value already
    // redacted so only the value is removed. Previews collapse whitespace, so
    // turning that newline back into a space loses nothing.
    let mut redacted =
        redact_secrets(&redacted.replace("[REDACTED_SECRET] ", "[REDACTED_SECRET]\n"))
            .replace("[REDACTED_SECRET]\n", "[REDACTED_SECRET] ");
    let partial = PARTIAL_TOKEN_PATTERNS.get_or_init(|| {
        compile_static_regexes(&[
            r"\bsk-[A-Za-z0-9_-]{6,}(?:\.\.\.|…)?",
            r"\b(?:ghp_|github_pat_|gho_|ghs_)[A-Za-z0-9_]{4,}(?:\.\.\.|…)?",
            r"\bxox[baprs]-[A-Za-z0-9-]{4,}(?:\.\.\.|…)?",
            r"\bAKIA[0-9A-Z]{8,}(?:\.\.\.|…)?",
            r"\bAIza[0-9A-Za-z_-]{8,}(?:\.\.\.|…)?",
            r"\beyJ[A-Za-z0-9_-]{10,}[A-Za-z0-9._-]*(?:\.\.\.|…)?",
            r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{6,}(?:\.\.\.|…)?",
        ])
    });
    for re in partial {
        replace_redaction_matches(&mut redacted, re, "[REDACTED_SECRET]");
    }
    redacted
}

/// Redact likely secrets from persisted tool output.
///
/// This is a best-effort safeguard for local session history files. It targets
/// high-confidence token/key patterns and common `KEY=VALUE` assignments used by
/// auth flows.
pub fn redact_secrets(text: &str) -> String {
    // Fast path to avoid regex work for most tool outputs.
    let lower = text.to_ascii_lowercase();

    if !text.contains("sk-")
        && !text.contains("ghp_")
        && !text.contains("github_pat_")
        && !text.contains("AIza")
        && !text.contains("ya29.")
        && !text.contains("xox")
        && !text.contains("AKIA")
        && !text.contains("-----BEGIN ")
        && !text.contains("eyJ")
        && !lower.contains("api_key")
        && !lower.contains("token")
        && !lower.contains("bearer ")
        && !lower.contains("password")
        && !lower.contains("secret")
        && !lower.contains("authorization")
        && !lower.contains("cookie")
    {
        logging::debug("secret redaction fast path skipped regex scan");
        return text.to_string();
    }

    logging::debug(&format!(
        "running secret redaction scan bytes={}",
        text.len()
    ));

    static DIRECT_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    static ASSIGNMENT_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();

    let direct_patterns = DIRECT_PATTERNS.get_or_init(|| {
        compile_static_regexes(&[
            r"sk-ant-(?:oat|ort)01-[A-Za-z0-9_-]{20,}",
            r"sk-or-v1-[A-Za-z0-9_-]{20,}",
            r"sk-obs1_[A-Za-z0-9_-]{20,}",
            r"ghp_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"ya29\.[A-Za-z0-9._-]{20,}",
            r"AIza[0-9A-Za-z_-]{20,}",
            r"xox[baprs]-[A-Za-z0-9-]{10,}",
            r"AKIA[0-9A-Z]{16}",
            r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]{20,}",
            r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            r"(?s)-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----.*?-----END (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
        ])
    });

    let assignment_patterns = ASSIGNMENT_PATTERNS.get_or_init(|| {
        compile_static_regexes(&[
            r"(?m)^\s*(OPENROUTER_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(CONIFER_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OPENCODE_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OPENCODE_GO_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(ZHIPU_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(ZAI_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(302AI_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(BASETEN_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(CORTECS_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(DEEPSEEK_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(FIRMWARE_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(HF_TOKEN\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(MOONSHOT_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(NEBIUS_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(SCALEWAY_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(STACKIT_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(GROQ_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(MISTRAL_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(PERPLEXITY_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(TOGETHER_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(DEEPINFRA_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(XAI_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(LMSTUDIO_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OLLAMA_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(CHUTES_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(CEREBRAS_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(VENICE_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OBSCURIFY_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(BELVEDIR_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OPENAI_COMPAT_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(ANTHROPIC_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(OPENAI_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(AZURE_OPENAI_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(CURSOR_API_KEY\s*=\s*)[^\r\n]+",
            r"(?m)^\s*(GITHUB_TOKEN\s*=\s*)[^\r\n]+",
            r"(?im)^\s*([A-Z][A-Z0-9_]*(?:API_KEY|TOKEN|SECRET|PASSWORD|COOKIE)\s*=\s*)[^\r\n]+",
            r"(?im)^\s*(AUTHORIZATION\s*[:=]\s*)[^\r\n]+",
        ])
    });

    let mut redacted = text.to_string();
    let mut redacted_keys: HashSet<String> = [
        "OPENROUTER_API_KEY",
        "CONIFER_API_KEY",
        "OPENCODE_API_KEY",
        "OPENCODE_GO_API_KEY",
        "ZHIPU_API_KEY",
        "ZAI_API_KEY",
        "302AI_API_KEY",
        "BASETEN_API_KEY",
        "CORTECS_API_KEY",
        "DEEPSEEK_API_KEY",
        "FIRMWARE_API_KEY",
        "HF_TOKEN",
        "MOONSHOT_API_KEY",
        "NEBIUS_API_KEY",
        "SCALEWAY_API_KEY",
        "STACKIT_API_KEY",
        "GROQ_API_KEY",
        "MISTRAL_API_KEY",
        "PERPLEXITY_API_KEY",
        "TOGETHER_API_KEY",
        "DEEPINFRA_API_KEY",
        "XAI_API_KEY",
        "LMSTUDIO_API_KEY",
        "OLLAMA_API_KEY",
        "CHUTES_API_KEY",
        "CEREBRAS_API_KEY",
        "VENICE_API_KEY",
        "OBSCURIFY_API_KEY",
        "BELVEDIR_API_KEY",
        "OPENAI_COMPAT_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "AZURE_OPENAI_API_KEY",
        "CURSOR_API_KEY",
        "GITHUB_TOKEN",
    ]
    .iter()
    .map(|k| (*k).to_string())
    .collect();

    for re in direct_patterns {
        replace_redaction_matches(&mut redacted, re, "[REDACTED_SECRET]");
    }

    for re in assignment_patterns {
        replace_redaction_matches(&mut redacted, re, "${1}[REDACTED_SECRET]");
    }

    // Also redact custom API key variable names configured at runtime.
    for source in [
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENAI_COMPAT_API_KEY_NAME",
    ] {
        let Some(key_name) = jcode_env::var(source)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        else {
            continue;
        };

        if !key_name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            logging::warn(&format!(
                "ignoring invalid custom secret key name from {source}"
            ));
            continue;
        }
        if !redacted_keys.insert(key_name.clone()) {
            continue;
        }

        let pattern = format!(r"(?m)^\s*({}\s*=\s*)[^\r\n]+", regex::escape(&key_name));
        if let Ok(re) = Regex::new(&pattern) {
            logging::debug(&format!(
                "adding custom secret redaction pattern for key={key_name}"
            ));
            replace_redaction_matches(&mut redacted, &re, "${1}[REDACTED_SECRET]");
        }
    }

    if redacted != text {
        logging::info("redacted secrets from message text");
    }

    redacted
}

pub const GENERATED_IMAGE_TOOL_NAME: &str = "image_generation";
pub const GENERATED_IMAGE_MAX_AUTO_VISION_BYTES: u64 = 20 * 1024 * 1024;

fn is_anthropic(provider: &str) -> bool {
    provider.eq_ignore_ascii_case("anthropic") || provider.eq_ignore_ascii_case("claude")
}

/// Per-attempt reasoning. Keep the full text for guardrail and partial-output
/// checks, but only persist each Claude summary with its own signature.
pub struct StreamedReasoning<'a> {
    provider: &'a str,
    replay: bool,
    text: String,
    signature: String,
    recorded: usize,
}

impl<'a> StreamedReasoning<'a> {
    pub fn new(provider: &'a str, replay: bool) -> Self {
        Self {
            provider,
            replay,
            text: String::new(),
            signature: String::new(),
            recorded: 0,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn push_text(&mut self, delta: &str) {
        self.text.push_str(delta);
    }

    pub fn push_signature(&mut self, delta: &str) {
        if self.replay && is_anthropic(self.provider) {
            self.signature.push_str(delta);
        }
    }

    pub fn end_block(&mut self, text_len: usize, items: &mut provider_native::ProviderNativeItems) {
        if self.replay && is_anthropic(self.provider) {
            items.push_anthropic_thinking(
                text_len,
                &self.text[self.recorded..],
                std::mem::take(&mut self.signature),
            );
            self.recorded = self.text.len();
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.signature.clear();
        self.recorded = 0;
    }

    /// Other providers still store their turn-level trace. Don't replay a
    /// partial Claude signature if the stream ended inside a thinking block.
    pub fn append_remaining(&self, blocks: &mut Vec<ContentBlock>) {
        push_reasoning_blocks(
            blocks,
            self.provider,
            &self.text[self.recorded..],
            None,
            self.replay,
        );
    }
}

/// Persist the model's reasoning for an assistant turn.
///
/// This always keeps a readable, history-only copy of the reasoning in the
/// transcript (`ContentBlock::ReasoningTrace`) so the thinking can be recalled
/// or debugged later. When `store_replay_context` is set, it *additionally*
/// stores the provider-specific replay block (`AnthropicThinking` /
/// `Reasoning`) that the provider needs echoed back on subsequent turns. To
/// avoid storing the same readable text twice, the history trace is skipped
/// when the replay block already captured the identical readable reasoning.
pub fn push_reasoning_blocks(
    blocks: &mut Vec<ContentBlock>,
    provider_name: &str,
    reasoning_content: &str,
    reasoning_signature: Option<&str>,
    store_replay_context: bool,
) {
    if reasoning_content.is_empty() {
        return;
    }

    // Whether the replay block we stored already contains the readable text.
    let mut readable_replay_stored = false;
    if store_replay_context {
        if is_anthropic(provider_name) {
            if let Some(signature) = reasoning_signature.filter(|s| !s.is_empty()) {
                blocks.push(ContentBlock::AnthropicThinking {
                    thinking: reasoning_content.to_string(),
                    signature: signature.to_string(),
                });
                readable_replay_stored = true;
            }
        } else if provider_name.eq_ignore_ascii_case("openai") {
            // OpenAI native reasoning items carry encrypted content, not readable
            // text, so a separate history trace is still required below.
        } else {
            blocks.push(ContentBlock::Reasoning {
                text: reasoning_content.to_string(),
            });
            readable_replay_stored = true;
        }
    }

    if !readable_replay_stored {
        blocks.push(ContentBlock::ReasoningTrace {
            text: reasoning_content.to_string(),
        });
    }
}

pub fn generated_image_tool_input(
    path: &str,
    metadata_path: Option<&str>,
    output_format: &str,
    revised_prompt: Option<&str>,
) -> serde_json::Value {
    logging::debug(&format!(
        "building generated image tool input path={path} format={output_format} has_metadata={} has_revised_prompt={}",
        metadata_path.is_some(),
        revised_prompt.is_some()
    ));
    serde_json::json!({
        "path": path,
        "metadata_path": metadata_path,
        "output_format": output_format,
        "revised_prompt": revised_prompt,
    })
}

pub fn generated_image_summary(
    path: &str,
    metadata_path: Option<&str>,
    output_format: &str,
    revised_prompt: Option<&str>,
) -> String {
    logging::debug(&format!(
        "building generated image summary path={path} format={output_format} has_metadata={} has_revised_prompt={}",
        metadata_path.is_some(),
        revised_prompt.is_some()
    ));
    let mut summary = format!("Generated image ({}) saved to `{}`.", output_format, path);
    if let Some(metadata_path) = metadata_path {
        summary.push_str(&format!("\nMetadata saved to `{}`.", metadata_path));
    }
    if let Some(revised_prompt) = revised_prompt.filter(|prompt| !prompt.trim().is_empty()) {
        summary.push_str("\n\nRevised prompt:\n");
        summary.push_str(revised_prompt.trim());
    }
    summary
}

pub fn generated_image_visual_context_blocks(
    path: &str,
    metadata_path: Option<&str>,
    output_format: &str,
    revised_prompt: Option<&str>,
) -> Option<Vec<ContentBlock>> {
    logging::debug(&format!(
        "building generated image visual context path={path} format={output_format}"
    ));
    let (media_type, data_b64) = generated_image_payload(path, output_format)?;
    let mut reminder = format!(
        "<system-reminder>\nA provider-native image generation call created `{}`. Jcode attached the image pixels as visual context for future turns because the active provider supports image input and the file is under the safe {} MB limit.\nFormat: {}",
        path,
        GENERATED_IMAGE_MAX_AUTO_VISION_BYTES / 1024 / 1024,
        output_format,
    );
    if let Some(metadata_path) = metadata_path.filter(|value| !value.trim().is_empty()) {
        reminder.push_str(&format!("\nMetadata: {}", metadata_path));
    }
    if let Some(revised_prompt) = revised_prompt.filter(|value| !value.trim().is_empty()) {
        reminder.push_str("\nRevised prompt:\n");
        reminder.push_str(revised_prompt.trim());
    }
    reminder.push_str("\n</system-reminder>");

    Some(vec![
        ContentBlock::Text {
            text: reminder,
            cache_control: None,
        },
        ContentBlock::Image {
            media_type,
            data: data_b64,
        },
    ])
}

/// Convert a provider-native generated image into the same rendered-image
/// representation used by image-producing tools. The tool-call anchor keeps
/// the image beside the synthetic `image_generation` row in the transcript.
pub fn generated_image_rendered_image(
    id: &str,
    path: &str,
    output_format: &str,
) -> Option<jcode_session_types::RenderedImage> {
    let (media_type, data) = generated_image_payload(path, output_format)?;
    Some(jcode_session_types::RenderedImage {
        history_message_index: None,
        media_type,
        data,
        label: Some(path.to_string()),
        source: jcode_session_types::RenderedImageSource::ToolResult {
            tool_name: GENERATED_IMAGE_TOOL_NAME.to_string(),
        },
        anchor: Some(jcode_session_types::RenderedImageAnchor::ToolCall { id: id.to_string() }),
    })
}

fn generated_image_payload(path: &str, output_format: &str) -> Option<(String, String)> {
    let path_ref = Path::new(path);
    let metadata = std::fs::metadata(path_ref).ok()?;
    if !metadata.is_file() || metadata.len() > GENERATED_IMAGE_MAX_AUTO_VISION_BYTES {
        logging::warn(&format!(
            "skipping generated image payload path={path} is_file={} bytes={} limit={}",
            metadata.is_file(),
            metadata.len(),
            GENERATED_IMAGE_MAX_AUTO_VISION_BYTES
        ));
        return None;
    }

    let data = match std::fs::read(path_ref) {
        Ok(data) => data,
        Err(err) => {
            logging::error(&format!(
                "failed to read generated image path={path}: {err}"
            ));
            return None;
        }
    };
    // The media type comes from the bytes, not the extension or the requested
    // output format, and non-provider formats are converted (#1712).
    let image = match crate::image_normalize::normalize_image_bytes(data) {
        Ok(image) => image,
        Err(reason) => {
            logging::warn(&format!(
                "skipping generated image payload path={path} format={output_format}: {reason}"
            ));
            return None;
        }
    };
    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&image.data);
    Some((image.media_type.to_string(), data_b64))
}

#[cfg(test)]
mod tests;
