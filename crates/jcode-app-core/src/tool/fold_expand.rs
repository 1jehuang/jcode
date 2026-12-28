//! `fold_expand`: recover the original behind a folded tool-output ref.
//!
//! With `features.output_folding` enabled, large tool results are folded once,
//! at capture time, before entering session history, and the folded text cites
//! a ref id pointing at the stored original. This tool is the sanctioned way
//! for the model to read that original back.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use super::{Registry, Tool, ToolContext, ToolOutput};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

pub struct FoldExpandTool;

/// One-line registration hook for Registry::default so tool/mod.rs stays lean.
pub(super) fn register(
    tools: &mut HashMap<String, Arc<dyn Tool>>,
    timings: &mut Vec<(String, u128)>,
) {
    let start = Instant::now();
    let name = FoldExpandTool.name();
    Registry::insert_tool(tools, name, FoldExpandTool::new());
    timings.push((name.to_string(), start.elapsed().as_millis()));
}

impl FoldExpandTool {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for FoldExpandTool {
    fn name(&self) -> &str {
        "fold_expand"
    }

    fn description(&self) -> &str {
        "Return the original tool output behind a fold ref. When jcode folds a \
         large tool result, the stored text ends with a line like \
         '[folded <ref_id> (original N bytes). Use the fold_expand tool with ref \
         <ref_id> to recover the full output.]'; pass that ref_id here to read \
         the original content back (capped at 512 KiB)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "intent": super::intent_schema_property(),
                "ref": {
                    "type": "string",
                    "description": "The fold ref id cited in a folded tool output, e.g. 'a1b2c3d4e5f60789-1234.txt'."
                }
            },
            "required": ["ref"]
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(rename = "ref")]
            ref_id: String,
        }
        let raw: Raw = serde_json::from_value(input)
            .map_err(|err| anyhow!("invalid fold_expand input: {err}"))?;
        let text = crate::folding::expand_ref_for_session(&ctx.session_id, &raw.ref_id)
            .ok_or_else(|| {
                anyhow!(
                    "no folded content found for ref '{}'. The ref must come from a folded \
                     tool output produced by this session, and output folding must be \
                     enabled on the daemon that produced it.",
                    raw.ref_id
                )
            })?;
        Ok(ToolOutput::new(text)
            .with_title("fold_expand")
            .with_metadata(crate::agent::fold_expanded_metadata()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Tool, ToolContext, ToolExecutionMode};
    use serde_json::json;

    struct HomeGuard {
        previous: Option<std::ffi::OsString>,
    }
    impl HomeGuard {
        fn new(path: &std::path::Path) -> Self {
            let previous = crate::env::var_os("JCODE_HOME");
            crate::env::set_var("JCODE_HOME", path);
            Self { previous }
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                crate::env::set_var("JCODE_HOME", previous);
            } else {
                crate::env::remove_var("JCODE_HOME");
            }
        }
    }

    fn ctx() -> ToolContext {
        ToolContext {
            session_id: "fold-expand-test".to_string(),
            message_id: "m".to_string(),
            tool_call_id: "c".to_string(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: ToolExecutionMode::Direct,
        }
    }

    fn isolated_home() -> (tempfile::TempDir, HomeGuard) {
        let tmp = tempfile::tempdir().unwrap();
        let guard = HomeGuard::new(tmp.path());
        (tmp, guard)
    }

    #[tokio::test]
    async fn register_adds_fold_expand_with_timing() {
        let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
        let mut timings = Vec::new();
        register(&mut tools, &mut timings);
        assert!(tools.contains_key("fold_expand"));
        assert_eq!(timings.len(), 1);
        assert_eq!(timings[0].0, "fold_expand");
    }

    #[test]
    fn tool_metadata_exposes_schema_and_description() {
        let tool = FoldExpandTool::new();
        assert!(tool.description().contains("fold ref"));
        let schema = tool.parameters_schema();
        assert!(schema.get("properties").is_some());
        assert!(schema["properties"].get("ref").is_some());
        assert_eq!(tool.name(), "fold_expand");
    }

    #[test]
    fn home_guard_restores_previous_overlay_value() {
        // With JCODE_HOME already set in the overlay, the guard must put that
        // value back instead of removing the variable.
        let _env = crate::storage::lock_test_env();
        let previous = tempfile::tempdir().unwrap();
        crate::env::set_var("JCODE_HOME", previous.path());
        {
            let (_tmp, _guard) = isolated_home();
            let current = crate::env::var_os("JCODE_HOME").unwrap();
            assert_ne!(current, previous.path().as_os_str());
        }
        let restored = crate::env::var_os("JCODE_HOME").unwrap();
        assert_eq!(restored, previous.path().as_os_str());
        crate::env::remove_var("JCODE_HOME");
    }

    #[tokio::test]
    async fn execute_returns_ledger_content_for_valid_ref() {
        let _env = crate::storage::lock_test_env();
        let (_tmp, _guard) = isolated_home();
        let text = "WARN down\n".repeat(200);
        let folded =
            crate::folding::fold_tool_output_for_session("fold-expand-test", "bash", &text, false);
        assert!(folded.folded, "test text must fold");
        let ref_id = folded.ref_id.unwrap();
        let out = FoldExpandTool::new()
            .execute(json!({ "ref": ref_id }), ctx())
            .await
            .unwrap();
        assert_eq!(out.output, text);
        assert_eq!(out.title.as_deref(), Some("fold_expand"));
        assert!(
            out.metadata
                .as_ref()
                .is_some_and(|meta| { meta.get("fold_expanded").is_some() })
        );
    }

    #[tokio::test]
    async fn execute_rejects_ref_owned_by_another_session() {
        let _env = crate::storage::lock_test_env();
        let (_tmp, _guard) = isolated_home();
        let text = "WARN down\n".repeat(200);
        let folded = crate::folding::fold_tool_output_for_session(
            "some-other-session",
            "bash",
            &text,
            false,
        );
        assert!(folded.folded, "test text must fold");
        let ref_id = folded.ref_id.unwrap();
        let err = FoldExpandTool::new()
            .execute(json!({ "ref": ref_id }), ctx())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no folded content found"));
    }

    #[tokio::test]
    async fn execute_rejects_unknown_ref() {
        let _env = crate::storage::lock_test_env();
        let (_tmp, _guard) = isolated_home();
        let err = FoldExpandTool::new()
            .execute(json!({ "ref": "0123456789abcdef-99.txt" }), ctx())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no folded content found"));
    }

    #[tokio::test]
    async fn execute_rejects_malformed_input() {
        let _env = crate::storage::lock_test_env();
        let (_tmp, _guard) = isolated_home();
        let err = FoldExpandTool::new()
            .execute(json!({ "wrong": "field" }), ctx())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid fold_expand input"));
    }
}
