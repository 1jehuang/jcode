use super::*;
use serde_json::json;
use std::sync::Arc;

struct EchoTool;

#[async_trait::async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "Echo test input"
    }

    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        if input["lost"] == true {
            return Err(crate::tool::remote_exec::UnknownToolOutcome::new("test")
                .with_partial(ToolOutput::new("Task ID: device-only"))
                .into());
        }
        Ok(ToolOutput::new(input["text"].as_str().unwrap_or_default()))
    }
}

#[tokio::test]
async fn batch_does_not_downgrade_a_missing_worker_receipt_to_partial_success() {
    let registry = registry_with_batch_and_echo().await;
    registry
        .register("test_image".into(), Arc::new(ImageTool))
        .await;
    let mut error = registry
        .execute(
            "batch",
            json!({"tool_calls":[
                {"tool":"echo","parameters":{"text":"committed"}},
                {"tool":"test_image","parameters":{"data":"sibling-image", "slow":true}},
                {"tool":"echo","parameters":{"lost":true}},
                {"tool":"echo","parameters":{"text":"must-not-run"}}
            ]}),
            test_context(),
        )
        .await
        .err()
        .unwrap();
    assert!(
        error.is::<crate::tool::remote_exec::UnknownToolOutcome>(),
        "{error:#}"
    );
    assert!(error.to_string().contains("Successful subcalls: 2"));
    assert!(!format!("{error:?}").contains("committed"));
    let (text, blocks) = crate::agent::tool_error_result("batch", &mut error);
    assert!(text.contains("committed"));
    assert!(!text.contains("device-only"));
    assert!(text.contains("Skipped:"));
    assert!(!text.contains("must-not-run"));
    assert!(
        matches!(&blocks[1], crate::message::ContentBlock::Image { data, .. } if data == "sibling-image")
    );
    assert!(
        matches!(&blocks[0], crate::message::ContentBlock::ToolResult {
        content, is_error: Some(true), ..
    } if content == &text)
    );
}

fn test_context() -> ToolContext {
    ToolContext {
        session_id: "batch-registry-lifetime".to_string(),
        message_id: "message".to_string(),
        tool_call_id: "batch-call".to_string(),
        working_dir: None,
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: super::super::ToolExecutionMode::Direct,
    }
}

async fn registry_with_batch_and_echo() -> Registry {
    let registry = Registry::empty();
    let mut tools = registry.tools.write().await;
    tools.insert("echo".to_string(), Arc::new(EchoTool));
    tools.insert(
        "batch".to_string(),
        Arc::new(BatchTool::new(registry.downgrade())),
    );
    drop(tools);
    registry
}

#[tokio::test]
async fn registry_tool_map_drops_after_external_owners_are_dropped() {
    let registry = Registry::empty();
    let tools = Arc::downgrade(&registry.tools);

    registry.tools.write().await.insert(
        "batch".to_string(),
        Arc::new(BatchTool::new(registry.downgrade())) as Arc<dyn Tool>,
    );

    drop(registry);

    assert!(
        tools.upgrade().is_none(),
        "BatchTool must not strongly retain the registry tool map that owns it"
    );
}

#[tokio::test]
async fn batch_executes_through_surviving_registry_clone() {
    let registry = registry_with_batch_and_echo().await;
    let surviving_clone = registry.clone();
    drop(registry);

    let output = surviving_clone
        .execute(
            "batch",
            json!({
                "tool_calls": [{
                    "tool": "echo",
                    "intent": "Verify the surviving registry clone",
                    "parameters": {"text": "still alive"}
                }]
            }),
            test_context(),
        )
        .await
        .expect("batch should use the surviving registry clone's tool map");

    assert!(output.output.contains("still alive"));
    assert!(output.output.contains("Completed: 1 succeeded, 0 failed"));
}

#[tokio::test]
async fn batch_fails_cleanly_after_registry_tool_map_is_dropped() {
    let registry = registry_with_batch_and_echo().await;
    let batch = registry
        .tools
        .read()
        .await
        .get("batch")
        .cloned()
        .expect("batch tool should be registered");
    drop(registry);

    let error = batch
        .execute(
            json!({
                "tool_calls": [{
                    "tool": "echo",
                    "intent": "Verify clean teardown",
                    "parameters": {"text": "unreachable"}
                }]
            }),
            test_context(),
        )
        .await
        .expect_err("batch should reject execution after its registry is gone");

    assert_eq!(
        error.to_string(),
        "Batch tool registry is no longer available"
    );
}

#[test]
fn description_is_compact_and_explains_flat_parallel_calls() {
    assert!(BATCH_DESCRIPTION.contains("Run independent tool calls in parallel"));
    assert!(BATCH_DESCRIPTION.contains("sibling fields"));
    assert!(BATCH_DESCRIPTION.contains("tool, intent"));
    assert!(BATCH_DESCRIPTION.contains("Do not batch dependent calls or nest batch"));
    assert!(BATCH_DESCRIPTION.len() <= 200);
}

#[test]
fn test_normalize_flat_params() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "file_path": "file1.txt"},
            {"tool": "read", "file_path": "file2.txt"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 2);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params["file_path"], "file1.txt");
}

#[test]
fn test_normalize_already_nested() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "parameters": {"file_path": "file1.txt"}}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 1);
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params["file_path"], "file1.txt");
}

#[test]
fn test_normalize_forwards_top_level_intent_into_nested_parameters() {
    let input = json!({
        "tool_calls": [{
            "tool": "read",
            "intent": "Inspect the batch renderer",
            "parameters": {"file_path": "src/tui/ui_messages.rs"}
        }]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    let params = parsed.tool_calls[0].parameters.as_ref().unwrap();

    assert_eq!(params["intent"], "Inspect the batch renderer");
    assert_eq!(params["file_path"], "src/tui/ui_messages.rs");
}

#[test]
fn test_normalize_name_key_to_tool() {
    let input = json!({
        "tool_calls": [
            {"name": "read", "parameters": {"file_path": "file1.txt"}},
            {"name": "grep", "pattern": "foo", "path": "src/"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 2);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    let params0 = parsed.tool_calls[0].parameters.as_ref().unwrap();
    assert_eq!(params0["file_path"], "file1.txt");
    assert_eq!(parsed.tool_calls[1].tool, "grep");
    let params1 = parsed.tool_calls[1].parameters.as_ref().unwrap();
    assert_eq!(params1["pattern"], "foo");
}

#[test]
fn test_normalize_mixed_tool_and_name_keys() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "parameters": {"file_path": "a.rs"}},
            {"name": "read", "parameters": {"file_path": "b.rs"}},
            {"tool": "grep", "pattern": "test"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();
    assert_eq!(parsed.tool_calls.len(), 3);
    assert_eq!(parsed.tool_calls[0].tool, "read");
    assert_eq!(parsed.tool_calls[1].tool, "read");
    assert_eq!(parsed.tool_calls[2].tool, "grep");
}

#[test]
fn test_normalize_wrapper_name_and_child_tool_keys_collide() {
    // Issue #1811: an MCP sub-call carries `name` (the batch child dispatcher)
    // beside `tool` (the raw MCP tool name). `ToolCallInput.tool` treats
    // `name` as an alias, so leaving both keys in place makes serde fail with
    // ``duplicate field `tool` `` before any request is sent. The wrapper
    // `name` must be discarded when `tool` is present.
    let input = json!({
        "intent": "Run an MCP lookup",
        "tool_calls": [
            {
                "name": "mcp_call",
                "tool": "example_lookup",
                "server": "example_server",
                "arguments": {},
                "intent": "Look up an example record"
            }
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized)
        .expect("colliding name/tool keys must deserialize after normalization");
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].tool, "example_lookup");
    let raw = &parsed.tool_calls[0];
    assert!(
        raw.parameters.is_some(),
        "arguments alias becomes parameters"
    );
}

#[test]
fn test_normalize_fold_keeps_name_out_of_child_parameters() {
    // When the flat form is folded into `parameters`, a leftover `name` key
    // must be excluded like `tool` itself: it selects the wrapper, not the
    // child tool's input.
    let input = json!({
        "tool_calls": [
            {"tool": "example_lookup", "name": "mcp_call", "server": "example_server"}
        ]
    });

    let normalized = normalize_batch_input(input);
    let call = &normalized["tool_calls"][0];
    assert!(
        call.get("name").is_none(),
        "leftover `name` must not survive normalization"
    );
    assert_eq!(call["parameters"]["server"], "example_server");
    assert!(
        call["parameters"].get("name").is_none(),
        "`name` must not be folded into the child parameters"
    );
}

#[test]
fn test_normalize_arguments_aliases_to_parameters() {
    let input = json!({
        "tool_calls": [
            {"tool": "read", "arguments": {"file_path": "a.rs"}},
            {"tool": "read", "args": {"file_path": "b.rs"}},
            {"tool": "read", "input": {"file_path": "c.rs"}}
        ]
    });

    let normalized = normalize_batch_input(input);
    let parsed: BatchInput = serde_json::from_value(normalized).unwrap();

    assert_eq!(parsed.tool_calls.len(), 3);
    assert_eq!(
        parsed.tool_calls[0].parameters.as_ref().unwrap()["file_path"],
        "a.rs"
    );
    assert_eq!(
        parsed.tool_calls[1].parameters.as_ref().unwrap()["file_path"],
        "b.rs"
    );
    assert_eq!(
        parsed.tool_calls[2].parameters.as_ref().unwrap()["file_path"],
        "c.rs"
    );
}

#[test]
fn test_schema_only_requires_tool() {
    let registry = Registry {
        turn_scope: None,
        mcp_policy: Arc::default(),
        tools: std::sync::Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
        skills: std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::skill::SkillRegistry::default(),
        )),
        compaction: std::sync::Arc::new(tokio::sync::RwLock::new(
            crate::compaction::CompactionManager::new(),
        )),
    };
    let schema = BatchTool::new(registry.downgrade()).parameters_schema();

    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["required"],
        // Nested batch entries require `intent` alongside `tool` so every
        // fanned-out call carries a display label, matching the central
        // intent requirement in `ensure_intent_in_schema` (8505080a6).
        json!(["tool", "intent"])
    );
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["additionalProperties"],
        json!(true)
    );
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["properties"]["tool"]["description"],
        json!("Tool name.")
    );
    assert!(schema["properties"]["tool_calls"]["items"]["properties"]["intent"].is_object());
    assert!(schema["properties"]["tool_calls"]["items"]["properties"]["parameters"].is_null());
}

#[test]
fn test_schema_keeps_flat_generic_subcall_shape() {
    let schema = generic_batch_schema();

    assert!(schema["properties"]["tool_calls"]["description"].is_null());
    assert!(schema["properties"]["tool_calls"]["items"]["description"].is_null());
    assert_eq!(
        schema["properties"]["tool_calls"]["items"]["properties"]
            .as_object()
            .map(|props| props.len()),
        Some(2)
    );
    assert!(schema["properties"]["tool_calls"]["items"]["oneOf"].is_null());
}

#[test]
fn subcall_level_accept_large_output_is_forwarded_into_parameters() {
    // Models place the flag beside `tool` rather than inside `parameters`, the
    // same mistake they already make with `intent`. The guard runs per sub-call
    // on that sub-call's parameters, so a flag left at the wrong level is
    // silently dropped and the sub-call withheld again.
    let input = serde_json::json!({
        "tool_calls": [{
            "tool": "agentgrep",
            "accept_large_output": true,
            "parameters": { "query": "x" },
        }]
    });
    let out = super::normalize_batch_input(input);
    assert_eq!(
        out["tool_calls"][0]["parameters"][jcode_tool_core::ACCEPT_LARGE_OUTPUT_KEY],
        serde_json::json!(true),
        "flag beside `tool` must reach the sub-call parameters"
    );
}

#[test]
fn subcall_level_accept_large_output_does_not_override_an_explicit_value() {
    // An explicit `false` inside parameters is a deliberate choice for that one
    // sub-call and must win over a blanket flag beside `tool`.
    let input = serde_json::json!({
        "tool_calls": [{
            "tool": "agentgrep",
            "accept_large_output": true,
            "parameters": { "query": "x", "accept_large_output": false },
        }]
    });
    let out = super::normalize_batch_input(input);
    assert_eq!(
        out["tool_calls"][0]["parameters"][jcode_tool_core::ACCEPT_LARGE_OUTPUT_KEY],
        serde_json::json!(false),
        "explicit per-subcall value must win"
    );
}

struct ImageTool;

#[async_trait::async_trait]
impl Tool for ImageTool {
    fn name(&self) -> &str {
        "test_image"
    }
    fn description(&self) -> &str {
        "Image fixture"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object"})
    }
    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        if input["fail"] == true {
            anyhow::bail!("fixture failure");
        }
        if input["slow"] == true {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let data = input["data"].as_str().unwrap();
        Ok(ToolOutput::new("image").with_labeled_image("image/png", data, format!("{data}.png")))
    }
}

#[tokio::test]
async fn batch_preserves_images_in_input_order_across_failures() {
    let registry = registry_with_batch_and_echo().await;
    registry
        .tools
        .write()
        .await
        .insert("test_image".into(), Arc::new(ImageTool));
    let output = registry
        .execute(
            "batch",
            json!({"tool_calls": [
                {"tool": "test_image", "parameters": {"data": "first", "slow": true}},
                {"tool": "test_image", "parameters": {"fail": true}},
                {"tool": "test_image", "parameters": {"data": "last"}}
            ]}),
            test_context(),
        )
        .await
        .unwrap();
    assert_eq!(
        output
            .images
            .iter()
            .map(|i| i.data.as_str())
            .collect::<Vec<_>>(),
        ["first", "last"]
    );
    assert_eq!(output.images[0].label.as_deref(), Some("first.png"));
    assert_eq!(output.images[1].media_type, "image/png");
    assert!(output.output.contains("Completed: 2 succeeded, 1 failed"));
}
