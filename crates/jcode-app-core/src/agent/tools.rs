use crate::message::{ContentBlock, ToolCall};
use crate::terminal_println as println;
use crate::tool::ToolOutput;

pub(super) const MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY: usize = 512 * 1024;

/// Mark a tool output as already expanded so downstream history capture
/// never folds it again: the model asked for the original and must get it.
pub(crate) const FOLD_EXPANDED_METADATA_KEY: &str = "fold_expanded";

/// Metadata payload marking a `fold_expand` result as exempt from folding.
pub(crate) fn fold_expanded_metadata() -> serde_json::Value {
    serde_json::json!({ FOLD_EXPANDED_METADATA_KEY: true })
}

/// True when the output came from `fold_expand` and must never fold.
fn is_fold_expanded(metadata: &Option<serde_json::Value>) -> bool {
    metadata
        .as_ref()
        .is_some_and(|meta| meta.get(FOLD_EXPANDED_METADATA_KEY).is_some())
}

/// A fold only ships when the session could actually recover the original:
/// it must be allowed to call `fold_expand` under the current session policy
/// (allow list, disabled set, creation ceiling). Otherwise the model is handed
/// a shortened result citing a tool it is forbidden to call.
fn fold_expand_reachable(session: &str) -> bool {
    crate::tool::session_permits(session, "fold_expand")
}

/// Fold a finished tool output for history when `features.output_folding` is on.
///
/// Folding happens exactly once, at capture time. The folded form is what gets
/// stored and resent on later turns, so already-sent history is never rewritten
/// and provider prompt caches stay valid. Failed tool calls (`is_error`) are
/// never folded: error content is what the model needs verbatim to recover.
/// `fold_expand` results are exempt on both paths: they ARE the recovered
/// original, so folding them again hands the model back a shortened copy plus
/// a reference to the very content it just asked for.
pub(super) fn fold_tool_output_for_history(
    session_id: &str,
    tool_name: &str,
    output: &str,
    is_error: bool,
) -> String {
    if is_error
        || !crate::folding::enabled()
        || tool_name == "fold_expand"
        || !fold_expand_reachable(session_id)
    {
        return output.to_string();
    }
    let folded =
        crate::folding::fold_tool_output_for_session(session_id, tool_name, output, is_error);
    if folded.folded {
        folded.text
    } else {
        output.to_string()
    }
}

pub(super) fn cap_tool_output_for_history(
    session_id: &str,
    tool_name: &str,
    mut output: ToolOutput,
) -> ToolOutput {
    cap_tool_output_for_history_internal(session_id, tool_name, &mut output, false);
    output
}

/// The history cap stays on for failed receipts, but folding is skipped on
/// that path: error content is what the model needs verbatim to recover.
fn cap_tool_output_for_history_internal(
    session_id: &str,
    tool_name: &str,
    output: &mut ToolOutput,
    is_error: bool,
) {
    if is_fold_expanded(&output.metadata)
        || output.output.chars().count() <= MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY
    {
        output.output =
            fold_tool_output_for_history(session_id, tool_name, &output.output, is_error);
        return;
    }

    let original_chars = output.output.chars().count();
    let kept = crate::util::truncate_str(&output.output, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
    let kept_chars = kept.chars().count();
    output.output = format!(
        "{}\n\n[Tool output truncated by jcode: tool `{}` produced {} chars; kept first {} chars to protect the remote protocol, session history, and prompt cache. Redirect large logs to a file and read targeted sections.]",
        kept, tool_name, original_chars, kept_chars,
    );
}

/// History cap for SDK tool content that may fold. Test-only since the relay
/// path moved to the unfolded variant: no live caller folds SDK content.
#[cfg(test)]
pub(super) fn cap_sdk_tool_content_for_history(
    session_id: &str,
    tool_name: &str,
    content: String,
    is_error: bool,
) -> String {
    if content.chars().count() <= MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY {
        return fold_tool_output_for_history(session_id, tool_name, &content, is_error);
    }
    truncate_sdk_tool_content_for_history(tool_name, content)
}

/// Same byte cap as [`cap_sdk_tool_content_for_history`] but never folds.
/// Relayed rounds come from a remote agent loop (hosted models, SDK relay)
/// whose tools ran elsewhere: a locally stored fold ref is a dead citation
/// there, because `fold_expand` executes where the tool ran, next to a
/// ledger that never saw this content. The `is_error` flag does not skip
/// the cap: an oversized failed result is truncated like any other, only
/// never folded. It stays a parameter so callers document which rounds are
/// relayed-error rounds, and so a future folding path keeps refusing to
/// fold them (relayed rounds never fold, error or not).
#[expect(
    unused_variables,
    reason = "is_error is deliberately unused: relayed rounds never fold, so the only job left for the flag is documentation at the call sites"
)]
pub(super) fn cap_sdk_tool_content_for_history_unfolded(
    tool_name: &str,
    content: String,
    is_error: bool,
) -> String {
    if content.chars().count() <= MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY {
        return content;
    }
    truncate_sdk_tool_content_for_history(tool_name, content)
}

fn truncate_sdk_tool_content_for_history(tool_name: &str, content: String) -> String {
    let original_chars = content.chars().count();
    let kept = crate::util::truncate_str(&content, MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
    let kept_chars = kept.chars().count();
    format!(
        "{}\n\n[Tool output truncated by jcode: tool `{}` produced {} chars; kept first {} chars to protect the remote protocol, session history, and prompt cache. Redirect large logs to a file and read targeted sections.]",
        kept, tool_name, original_chars, kept_chars,
    )
}

/// Build live media for the session. Each connection filters out videos unless
/// it opted in, since the same turn can have both terminal and mobile viewers.
///
/// This mirrors how `render_messages_and_media` derives media from persisted
/// session history (source = ToolResult), so live-streamed images match what a
/// later History reload would produce. `tool_name` and `tool_input` provide the
/// label fallback (e.g. the `read` tool's `file_path`); `tool_call_id` anchors
/// the image to its tool message in the transcript.
pub(super) fn tool_output_side_pane_images(
    tool_call_id: &str,
    tool_name: &str,
    tool_input: &serde_json::Value,
    output: &ToolOutput,
) -> Vec<jcode_session_types::RenderedImage> {
    if output.images.is_empty() {
        return Vec::new();
    }
    let fallback_label = tool_input
        .get("file_path")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let mut videos = crate::session::RenderedVideoBudget::default();
    output
        .images
        .iter()
        .filter(|img| {
            !img.media_type.starts_with("video/") || videos.accept(&img.media_type, &img.data)
        })
        .map(|img| jcode_session_types::RenderedImage {
            history_message_index: None,
            media_type: img.media_type.clone(),
            data: img.data.clone(),
            label: img
                .label
                .as_ref()
                .map(|label| label.trim().to_string())
                .filter(|label| !label.is_empty())
                .or_else(|| fallback_label.clone()),
            source: jcode_session_types::RenderedImageSource::ToolResult {
                tool_name: tool_name.to_string(),
            },
            anchor: Some(jcode_session_types::RenderedImageAnchor::ToolCall {
                id: tool_call_id.to_string(),
            }),
        })
        .collect()
}

/// Metadata key a tool sets to load deferred tool definitions into context.
/// Value: array of registry tool names (e.g. `mcp__github__create_issue`).
pub(crate) const TOOL_REFERENCES_METADATA_KEY: &str = "tool_references";

/// Tool names a tool output asks to load via provider-native tool references.
pub(crate) fn tool_output_references(output: &ToolOutput) -> Vec<String> {
    output
        .metadata
        .as_ref()
        .and_then(|meta| meta.get(TOOL_REFERENCES_METADATA_KEY))
        .and_then(|refs| refs.as_array())
        .map(|refs| {
            refs.iter()
                .filter_map(|name| name.as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Build the same failed receipt for blocking, streaming and inline turns.
/// Keep completed batch siblings in the transcript, not in the outer error
/// that may travel back through a provider or be written to diagnostic logs.
pub fn tool_error_result(
    session_id: &str,
    id: &str,
    error: &mut anyhow::Error,
) -> (String, Vec<ContentBlock>) {
    let message = format!("Error: {error}");
    let output = if let Some(mut partial) = error
        .downcast_mut::<crate::tool::remote_exec::UnknownToolOutcome>()
        .and_then(|e| e.take_partial())
    {
        partial.output = format!("{message}\n\n{}", partial.output);
        // is_error=true: the receipt keeps the history cap but never folds.
        cap_tool_output_for_history_internal(session_id, "partial result", &mut partial, true);
        partial
    } else {
        ToolOutput::new(message)
    };
    let text = output.output.clone();
    let mut blocks = tool_output_to_content_blocks(id.into(), output);
    if let Some(ContentBlock::ToolResult { is_error, .. }) = blocks.first_mut() {
        *is_error = Some(true);
    }
    (text, blocks)
}

pub(super) fn tool_output_to_content_blocks(
    tool_use_id: String,
    output: ToolOutput,
) -> Vec<ContentBlock> {
    let references = tool_output_references(&output);
    let mut blocks = vec![ContentBlock::ToolResult {
        tool_use_id: tool_use_id.clone(),
        content: output.output,
        is_error: None,
    }];
    for img in output.images {
        let attachment = ContentBlock::attachment(img.media_type, img.data);
        let is_video = matches!(attachment, ContentBlock::Video { .. });
        blocks.push(attachment);
        if is_video {
            continue;
        }
        if let Some(label) = img.label.filter(|label| !label.trim().is_empty()) {
            blocks.push(ContentBlock::Text {
                text: format!(
                    "[Attached image associated with the preceding tool result: {}]",
                    label
                ),
                cache_control: None,
            });
        }
    }
    // References come last so image folding (which expects an image right
    // after its tool_result) is unaffected. Providers without native deferred
    // loading ignore them; the result text still names the tools.
    blocks.extend(
        references
            .into_iter()
            .map(|tool_name| ContentBlock::ToolReference {
                tool_use_id: tool_use_id.clone(),
                tool_name,
            }),
    );
    blocks
}

pub(super) fn print_tool_summary(tool: &ToolCall) {
    match tool.name.as_str() {
        "bash" => {
            if let Some(cmd) = tool.input.get("command").and_then(|v| v.as_str()) {
                let short = if cmd.len() > 60 {
                    format!("{}...", crate::util::truncate_str(cmd, 60))
                } else {
                    cmd.to_string()
                };
                println!("$ {}", short);
            }
        }
        "read" | "write" | "edit" => {
            if let Some(path) = tool.input.get("file_path").and_then(|v| v.as_str()) {
                println!("{}", path);
            }
        }
        "glob" | "grep" => {
            if let Some(pattern) = tool.input.get("pattern").and_then(|v| v.as_str()) {
                println!("'{}'", pattern);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authoritative_diff_text_survives_history_conversion_and_serialization() {
        let text =
            "Edited f\n\nFile diff:\n```diff\n--- f\n+++ f\n@@ -39,1 +39,1 @@\n-old\n+new\n```\n";
        let blocks = tool_output_to_content_blocks(
            "edit-call".into(),
            cap_tool_output_for_history("history-tests", "edit", ToolOutput::new(text)),
        );
        let serialized = serde_json::to_string(&blocks).unwrap();
        let restored: Vec<ContentBlock> = serde_json::from_str(&serialized).unwrap();
        assert!(
            matches!(&restored[0], ContentBlock::ToolResult { content, tool_use_id, .. }
            if content == text && tool_use_id == "edit-call")
        );
    }

    #[test]
    fn cap_tool_output_leaves_small_output_unchanged() {
        let output = ToolOutput::new("short output");
        let capped = cap_tool_output_for_history("history-tests", "bash", output.clone());
        assert_eq!(capped.output, output.output);
    }

    #[test]
    fn cap_tool_output_adds_visible_truncation_notice() {
        let output = ToolOutput::new("x".repeat(MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY + 10));
        let capped = cap_tool_output_for_history("history-tests", "bash", output);
        assert!(capped.output.len() < MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY + 1_000);
        assert!(capped.output.contains("Tool output truncated by jcode"));
        assert!(capped.output.contains("tool `bash` produced"));
        assert!(capped.output.contains("Redirect large logs to a file"));
    }

    #[test]
    fn cap_sdk_tool_content_adds_same_notice() {
        let capped = cap_sdk_tool_content_for_history(
            "history-tests",
            "custom",
            "y".repeat(MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY + 10),
            false,
        );
        assert!(capped.contains("Tool output truncated by jcode"));
        assert!(capped.contains("tool `custom` produced"));
    }

    #[test]
    fn cap_tool_output_notice_kept_chars_match_multibyte_truncation() {
        // truncate_str caps at bytes and cuts on a char boundary, so 4-byte
        // emoji output keeps a quarter of the cap in chars. The notice must
        // report the chars actually kept, not the cap.
        let multibyte = "\u{1F600}".repeat(MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY + 4);
        let capped =
            cap_tool_output_for_history("history-tests", "bash", ToolOutput::new(multibyte));
        let (kept_body, _) = capped
            .output
            .split_once("\n\n[Tool output truncated")
            .expect("multibyte input above the cap must truncate");
        let kept_chars = kept_body.chars().count();
        assert!(kept_chars < MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
        assert!(
            capped
                .output
                .contains(&format!("kept first {kept_chars} chars")),
            "notice must report the actually kept char count: {}",
            capped.output
        );
    }

    #[test]
    fn unfolded_error_result_above_cap_is_capped_not_folded() {
        // Greptile P1 regression: a failed SDK/hosted tool result above the
        // history cap must not enter saved history in full. It passes through
        // the same truncation as successful results and never gains a fold
        // ref, because relayed rounds cannot expand one.
        let error_text = "E connection refused: ".repeat(40_000);
        assert!(error_text.chars().count() > MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
        let capped = cap_sdk_tool_content_for_history_unfolded("custom", error_text.clone(), true);
        assert!(
            capped.chars().count() < error_text.chars().count(),
            "oversized error result must be capped, not stored in full"
        );
        assert!(capped.contains("Tool output truncated by jcode"));
        assert!(capped.contains("tool `custom` produced"));
        assert!(
            !capped.contains("[folded "),
            "error output must never carry a fold ref"
        );
        // Small error results stay verbatim: the cap only bites above the
        // limit.
        let small = "boom: no such tool";
        assert_eq!(
            cap_sdk_tool_content_for_history_unfolded("custom", small.to_string(), true),
            small
        );
    }

    #[test]
    fn cap_sdk_tool_content_notice_kept_chars_match_multibyte_truncation() {
        let multibyte = "\u{1F600}".repeat(MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY + 4);
        let capped = cap_sdk_tool_content_for_history("history-tests", "custom", multibyte, false);
        let (kept_body, _) = capped
            .split_once("\n\n[Tool output truncated")
            .expect("multibyte input above the cap must truncate");
        let kept_chars = kept_body.chars().count();
        assert!(kept_chars < MAX_TOOL_OUTPUT_CHARS_FOR_HISTORY);
        assert!(capped.contains(&format!("kept first {kept_chars} chars")));
    }

    /// Env-mutating tests must not race each other or the default-gate test:
    /// JCODE_* vars are process-global and tests run on parallel threads.
    /// Uses the shared storage test-env lock so other suites respect it too.
    fn folding_env_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::storage::lock_test_env()
    }

    #[test]
    fn folding_gated_off_by_default() {
        // Default config keeps the feature off, so folding code never runs and
        // output passes through byte-identical. The ambient $JCODE_HOME config
        // may enable folding (dev machines often do), so pin a fresh empty
        // home the same way config_edit_notice_tests does.
        let _env = folding_env_lock();
        let dir = tempfile::TempDir::new().expect("tempdir");
        let prev_home = crate::env::var_os("JCODE_HOME");
        // An exported JCODE_OUTPUT_FOLDING overrides the saved config, so a
        // parent-exported enabled value would break the default-off assertion.
        // Mask it for the test body and restore afterwards.
        let prev_folding = crate::env::var_os("JCODE_OUTPUT_FOLDING");
        crate::env::remove_var("JCODE_OUTPUT_FOLDING");
        crate::env::set_var("JCODE_HOME", dir.path());
        crate::config::invalidate_config_cache();
        let text = "line\n".repeat(1000);
        assert_eq!(
            fold_tool_output_for_history("history-tests", "bash", &text, false),
            text
        );
        match prev_home {
            Some(prev) => crate::env::set_var("JCODE_HOME", prev),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        match prev_folding {
            Some(prev) => crate::env::set_var("JCODE_OUTPUT_FOLDING", prev),
            None => crate::env::remove_var("JCODE_OUTPUT_FOLDING"),
        }
        crate::config::invalidate_config_cache();
    }

    #[test]
    fn folding_helper_never_touches_error_output() {
        // Errors are the one thing the model must see verbatim.
        let text = "line\n".repeat(1000);
        assert_eq!(
            fold_tool_output_for_history("history-tests", "bash", &text, true),
            text
        );
    }

    #[test]
    fn failed_partial_receipt_keeps_history_cap_but_never_folds() {
        // The UnknownToolOutcome receipt is an error result; folding it would
        // shorten content the model must see verbatim, so the path that caps
        // it must also refuse to fold it.
        let _env = folding_env_lock();
        let prev_home = crate::env::var_os("JCODE_HOME");
        let prev_folding = crate::env::var_os("JCODE_OUTPUT_FOLDING");
        let tmp = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", tmp.path());
        crate::env::set_var("JCODE_OUTPUT_FOLDING", "1");
        crate::config::invalidate_config_cache();
        assert!(crate::folding::enabled());
        let redundant = "WARN connection refused on port 5432, retrying\n".repeat(100);
        let mut output = ToolOutput::new(redundant.clone());
        // is_error=true is exactly what tool_error_result passes now.
        cap_tool_output_for_history_internal("history-tests", "partial result", &mut output, true);
        assert_eq!(
            output.output, redundant,
            "failed receipt must stay verbatim"
        );
        // The same content on the success path still folds: the skip is
        // scoped to the error path only.
        let folded =
            fold_tool_output_for_history("history-tests", "partial result", &redundant, false);
        assert!(folded.contains("[folded "));
        match prev_home {
            Some(prev) => crate::env::set_var("JCODE_HOME", prev),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        match prev_folding {
            Some(prev) => crate::env::set_var("JCODE_OUTPUT_FOLDING", prev),
            None => crate::env::remove_var("JCODE_OUTPUT_FOLDING"),
        }
        crate::config::invalidate_config_cache();
    }

    #[test]
    fn folding_enabled_by_env_folds_redundant_output() {
        // JCODE_OUTPUT_FOLDING is the env override; with a fresh isolated
        // jcode home the config cache reads it and folding engages.
        let _env = folding_env_lock();
        struct EnvGuard {
            home: Option<std::ffi::OsString>,
            folding: Option<std::ffi::OsString>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match self.home.take() {
                    Some(v) => crate::env::set_var("JCODE_HOME", v),
                    None => crate::env::remove_var("JCODE_HOME"),
                }
                match self.folding.take() {
                    Some(v) => crate::env::set_var("JCODE_OUTPUT_FOLDING", v),
                    None => crate::env::remove_var("JCODE_OUTPUT_FOLDING"),
                }
                crate::config::invalidate_config_cache();
            }
        }
        let guard = EnvGuard {
            home: crate::env::var_os("JCODE_HOME"),
            folding: crate::env::var_os("JCODE_OUTPUT_FOLDING"),
        };
        let tmp = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", tmp.path());
        crate::env::set_var("JCODE_OUTPUT_FOLDING", "1");
        // The config cache throttles reloads for 500ms in dependency builds
        // (cfg!(test) only zeroes the interval inside jcode-base itself), so
        // force a reload to observe the fresh overlay values.
        crate::config::invalidate_config_cache();
        assert!(crate::folding::enabled());
        let text = "WARN connection refused on port 5432, retrying\n".repeat(100);
        let folded = fold_tool_output_for_history("history-tests", "bash", &text, false);
        assert_ne!(folded, text);
        assert!(folded.contains("(x 100)"));
        assert!(folded.contains("[folded "));
        drop(guard);
    }
}

#[cfg(test)]
mod image_anchor_tests {
    use super::*;

    #[test]
    fn invalid_video_is_not_displayed_and_model_input_is_unchanged() {
        let output = ToolOutput::new("Video: screen.mp4").with_image("video/mp4", "bytes");
        assert!(
            tool_output_side_pane_images("call", "read", &serde_json::Value::Null, &output)
                .is_empty()
        );
        let blocks = tool_output_to_content_blocks("call".into(), output);
        assert!(
            matches!(&blocks[..], [ContentBlock::ToolResult { .. }, ContentBlock::Video { data, .. }] if data == "bytes")
        );
    }

    #[test]
    fn live_video_budget_never_suppresses_photos_or_model_blocks() {
        let mut output = ToolOutput::new("batch");
        for _ in 0..5 {
            output = output.with_image("video/webm", "GkXfow==");
        }
        let output = output.with_image("image/png", "photo");
        let media =
            tool_output_side_pane_images("call", "batch", &serde_json::Value::Null, &output);
        assert_eq!(media.len(), 5);
        assert!(media[..4].iter().all(|item| item.data == "GkXfow=="));
        assert_eq!(media[4].data, "photo");
        let blocks = tool_output_to_content_blocks("call".into(), output);
        assert_eq!(
            blocks
                .iter()
                .filter(|b| matches!(b, ContentBlock::Video { .. }))
                .count(),
            5
        );
    }

    #[test]
    fn live_batch_images_anchor_to_parent_and_have_no_history_boundary() {
        let output = ToolOutput::new("batch results")
            .with_labeled_image("image/png", "one", "first.png")
            .with_labeled_image("image/png", "two", "second.png");
        let images =
            tool_output_side_pane_images("parent-batch", "batch", &serde_json::json!({}), &output);
        assert_eq!(images.len(), 2);
        for image in &images {
            assert_eq!(
                image.anchor,
                Some(jcode_session_types::RenderedImageAnchor::ToolCall {
                    id: "parent-batch".into()
                })
            );
            assert_eq!(image.history_message_index, None);
        }
        assert_eq!(images[0].data, "one");
        assert_eq!(images[1].data, "two");
        assert_eq!(images[0].label.as_deref(), Some("first.png"));
    }
}
