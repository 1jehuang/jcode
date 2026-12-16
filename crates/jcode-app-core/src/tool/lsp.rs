//! `lsp`: diagnostics and navigation through the configured language server.
use super::{Tool, ToolContext, ToolOutput};
use crate::lsp::{self, PositionAction};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

pub(crate) struct LspTool;

impl LspTool {
    pub(crate) fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    action: String,
    file: String,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    character: Option<u32>,
    #[serde(default)]
    include_info: Option<bool>,
    #[serde(rename = "intent")]
    _intent: Option<String>,
    #[serde(rename = "accept_large_output")]
    _accept_large_output: Option<bool>,
}

#[async_trait]
impl Tool for LspTool {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        "Query the language server (LSP) for a file. Actions: diagnostics (errors/warnings refreshed from the current file contents, optionally including info/hints via include_info), hover (documentation and type at a position), definition (go-to-definition locations), references (all usages), symbols (struct/function/method outline with locations). Positions are 1-based line and character. Use diagnostics after edits or build errors; hover/definition/references/symbols to navigate without reading whole files. Servers start on demand: rust-analyzer (.rs), typescript-language-server (.ts/.js), pyright-langserver (.py), gopls (.go), clangd (C/C++); configure [lsp.servers.<id>] for others."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action", "file"],
            "properties": {
                "intent": super::intent_schema_property(),
                "action": {
                    "type": "string",
                    "enum": ["diagnostics", "hover", "definition", "references", "symbols"],
                    "description": "diagnostics: file errors/warnings. hover/definition/references: require line and character. symbols: outline for the whole file."
                },
                "file": {
                    "type": "string",
                    "description": "File path relative to the working directory."
                },
                "line": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based line number for hover/definition/references."
                },
                "character": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based column for hover/definition/references."
                },
                "include_info": {
                    "type": "boolean",
                    "description": "Include info and hint diagnostics in diagnostics output. Defaults false (errors and warnings only)."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let input: Input = serde_json::from_value(input)?;
        let action = input.action.trim().to_ascii_lowercase();
        let path = ctx.resolve_path(Path::new(&input.file));
        if !path.is_file() {
            anyhow::bail!("file does not exist: {}", path.display());
        }
        let config = crate::config::config().lsp.clone();
        match action.as_str() {
            "diagnostics" => {
                if !config.enabled {
                    return Ok(ToolOutput::new(lsp::unavailable_reason(&path, &config))
                        .with_title("LSP diagnostics"));
                }
                let wait = Duration::from_millis(config.request_timeout_ms.max(100));
                let Some(result) = lsp::diagnostics(&path, wait).await? else {
                    return Ok(ToolOutput::new(lsp::unavailable_reason(&path, &config))
                        .with_title("LSP diagnostics"));
                };
                let text = lsp::format_diagnostics(
                    &input.file,
                    &result,
                    input.include_info.unwrap_or(false),
                );
                Ok(ToolOutput::new(text).with_title("LSP diagnostics"))
            }
            "symbols" => {
                let text = lsp::symbols(&path).await?;
                Ok(ToolOutput::new(text).with_title("LSP symbols"))
            }
            "hover" | "definition" | "references" => {
                let some_line = input.line.ok_or_else(|| {
                    anyhow::anyhow!("action '{action}' requires a 1-based line")
                })?;
                let some_character = input.character.ok_or_else(|| {
                    anyhow::anyhow!("action '{action}' requires a 1-based character")
                })?;
                anyhow::ensure!(some_line >= 1, "line is 1-based and must be >= 1");
                anyhow::ensure!(some_character >= 1, "character is 1-based and must be >= 1");
                let position_action = match action.as_str() {
                    "hover" => PositionAction::Hover,
                    "definition" => PositionAction::Definition,
                    _ => PositionAction::References,
                };
                let text = lsp::position_request(
                    &path,
                    some_line,
                    some_character,
                    position_action,
                )
                .await?;
                Ok(ToolOutput::new(text).with_title(format!("LSP {action}")))
            }
            other => anyhow::bail!(
                "unknown lsp action '{}'. Use diagnostics, hover, definition, or references.",
                other
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Registry;

    fn context() -> ToolContext {
        ToolContext {
            session_id: "lsp-tool-test".into(),
            message_id: "msg".into(),
            tool_call_id: "call".into(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
        }
    }

    #[test]
    fn schema_declares_actions_and_position_contract() {
        let schema = LspTool.parameters_schema();
        assert_eq!(schema["required"], json!(["action", "file"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["properties"]["action"]["enum"],
            json!(["diagnostics", "hover", "definition", "references", "symbols"])
        );
        assert_eq!(schema["properties"]["line"]["minimum"], 1);
        assert_eq!(schema["properties"]["character"]["minimum"], 1);
    }

    #[tokio::test]
    async fn rejects_missing_file_and_bad_arguments() {
        let registry = Registry::empty();
        registry.register("lsp".into(), std::sync::Arc::new(LspTool)).await;
        let error = registry
            .execute(
                "lsp",
                json!({"action": "diagnostics", "file": "/definitely/not/here.rs"}),
                context(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("does not exist"));

        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a.txt");
        std::fs::write(&file, "hello").unwrap();
        let error = registry
            .execute(
                "lsp",
                json!({"action": "hover", "file": file.to_string_lossy()}),
                context(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("requires a 1-based line"));

        let error = registry
            .execute(
                "lsp",
                json!({"action": "bogus", "file": file.to_string_lossy()}),
                context(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown lsp action"));

        let error = registry
            .execute(
                "lsp",
                json!({"action": "hover", "file": file.to_string_lossy(), "line": 0, "character": 1}),
                context(),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("must be >= 1"));

        let output = registry
            .execute(
                "lsp",
                json!({"action": "diagnostics", "file": file.to_string_lossy()}),
                context(),
            )
            .await
            .unwrap();
        assert!(output.output.contains("No language server is configured"));
    }
}
