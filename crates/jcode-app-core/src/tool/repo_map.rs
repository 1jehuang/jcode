//! `repo_map`: compact structural map of the workspace with cached symbols.
use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

pub(crate) struct RepoMapTool;

impl RepoMapTool {
    pub(crate) fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    max_files: Option<u32>,
    #[serde(default)]
    max_chars: Option<u32>,
    #[serde(default)]
    refresh: Option<bool>,
    #[serde(rename = "intent")]
    _intent: Option<String>,
    #[serde(rename = "accept_large_output")]
    _accept_large_output: Option<bool>,
}

#[async_trait]
impl Tool for RepoMapTool {
    fn name(&self) -> &str {
        "repo_map"
    }

    fn description(&self) -> &str {
        "Compact structural map of the workspace: each code file with its line count and extracted symbols (functions, structs, classes, interfaces, methods, types) with line numbers. Use at the start of a task to orient in the codebase, or pass query to find definitions by symbol or path name. The symbol index is cached on disk and refreshed incrementally by file mtime and size; pass refresh=true to rebuild. Supports Rust, Python, TypeScript/JavaScript, Go, C/C++, Java, Kotlin, Ruby, PHP, Swift, Lua, and shell files; skips hidden, build, target, node_modules, and vendor directories. Use lsp for precise types, hover, references, and diagnostics."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "intent": super::intent_schema_property(),
                "path": {
                    "type": "string",
                    "description": "Optional subdirectory relative to the workspace root to map (default: whole workspace)."
                },
                "query": {
                    "type": "string",
                    "description": "Optional case-insensitive filter over file paths and symbol names. Matching paths show all symbols; otherwise only matching symbols are shown."
                },
                "max_files": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 1000,
                    "description": "Maximum files to include. Defaults to 120."
                },
                "max_chars": {
                    "type": "integer",
                    "minimum": 500,
                    "maximum": 60000,
                    "description": "Output character budget. Defaults to 12000."
                },
                "refresh": {
                    "type": "boolean",
                    "description": "Rebuild all symbols instead of reusing cached entries whose mtime and size are unchanged."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let input: Input = serde_json::from_value(input)?;
        let root = std::fs::canonicalize(ctx.resolve_path(Path::new(".")))
            .map_err(|error| anyhow::anyhow!("cannot resolve workspace root: {error}"))?;
        let requested = ctx.resolve_path(Path::new(input.path.as_deref().unwrap_or(".")));
        let scope_abs = std::fs::canonicalize(&requested).unwrap_or(requested);
        anyhow::ensure!(
            scope_abs.starts_with(&root),
            "path must be inside the workspace root {}",
            root.display()
        );
        anyhow::ensure!(
            scope_abs.is_dir(),
            "path is not a directory inside the workspace: {}",
            scope_abs.display()
        );
        let scope = if scope_abs == root {
            None
        } else {
            Some(
                scope_abs
                    .strip_prefix(&root)
                    .unwrap_or(&scope_abs)
                    .to_string_lossy()
                    .replace('\\', "/"),
            )
        };
        let index = crate::repo_map::build_index(&root, input.refresh.unwrap_or(false))?;
        let max_files = input.max_files.unwrap_or(120).clamp(1, 1000) as usize;
        let max_chars = input.max_chars.unwrap_or(12_000).clamp(500, 60_000) as usize;
        let text = crate::repo_map::render_repo_map(
            &index,
            scope.as_deref(),
            input.query.as_deref(),
            max_files,
            max_chars,
        );
        Ok(ToolOutput::new(text).with_title("Repo map"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Registry;

    fn context(working_dir: Option<std::path::PathBuf>) -> ToolContext {
        ToolContext {
            session_id: "repo-map-tool-test".into(),
            message_id: "msg".into(),
            tool_call_id: "call".into(),
            working_dir,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::AgentTurn,
        }
    }

    #[test]
    fn schema_documents_filters_and_budgets() {
        let schema = RepoMapTool.parameters_schema();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["max_files"]["minimum"], 1);
        assert_eq!(schema["properties"]["max_chars"]["minimum"], 500);
        assert!(schema["properties"]["query"]["description"]
            .as_str()
            .unwrap()
            .contains("case-insensitive"));
    }

    #[tokio::test]
    async fn maps_workspace_filters_and_rejects_outside_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn hello_world() {}\npub struct Greeter;\n",
        )
        .unwrap();
        std::fs::write(root.join("src/other.py"), "def unrelated():\n    pass\n").unwrap();

        let registry = Registry::empty();
        registry
            .register("repo_map".into(), std::sync::Arc::new(RepoMapTool::new()))
            .await;

        let output = registry
            .execute(
                "repo_map",
                json!({}),
                context(Some(root.to_path_buf())),
            )
            .await
            .unwrap();
        assert!(output.output.contains("src/lib.rs (2 lines)"), "{}", output.output);
        assert!(output.output.contains("fn hello_world L1"), "{}", output.output);
        assert!(output.output.contains("struct Greeter L2"), "{}", output.output);
        assert!(output.output.contains("src/other.py"), "{}", output.output);

        let queried = registry
            .execute(
                "repo_map",
                json!({"query": "greeter"}),
                context(Some(root.to_path_buf())),
            )
            .await
            .unwrap();
        assert!(queried.output.contains("struct Greeter"), "{}", queried.output);
        assert!(!queried.output.contains("hello_world"), "{}", queried.output);
        assert!(!queried.output.contains("src/other.py"), "{}", queried.output);

        let scoped = registry
            .execute(
                "repo_map",
                json!({"path": "src"}),
                context(Some(root.to_path_buf())),
            )
            .await
            .unwrap();
        assert!(scoped.output.contains("src/lib.rs"), "{}", scoped.output);

        let error = registry
            .execute(
                "repo_map",
                json!({"path": ".."}),
                context(Some(root.to_path_buf())),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("inside the workspace root"), "{error}");

        let error = registry
            .execute(
                "repo_map",
                json!({"path": "src/lib.rs"}),
                context(Some(root.to_path_buf())),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a directory"), "{error}");
    }
}
