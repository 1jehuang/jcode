//! Optional display metadata, not part of any tool's execution contract.
use super::{ToolDefinition, Value};

const KEY: &str = "progress_pct";

// Keep the schema cost bounded and never extend external tools or batch children.
fn eligible(name: &str) -> bool {
    matches!(
        name,
        "agentgrep" | "apply_patch" | "bash" | "batch" | "edit" | "read" | "todo" | "write"
    )
}

pub(super) fn advertise(def: &mut ToolDefinition) {
    if eligible(&def.name)
        && let Some(properties) = def
            .input_schema
            .get_mut("properties")
            .and_then(Value::as_object_mut)
    {
        properties.insert(KEY.into(), serde_json::json!({"type": "integer"}));
    }
}

pub(super) fn strip(name: &str, input: &mut Value) {
    if eligible(name)
        && let Some(object) = input.as_object_mut()
    {
        object.remove(KEY);
    }
}

pub fn writes_todos(name: &str, input: &Value) -> bool {
    jcode_tool_types::resolve_tool_name(name) == "todo"
        && super::todo::todo_write_mode(input) != "read"
}

pub fn estimate(name: &str, input: &Value) -> Option<u8> {
    if !eligible(jcode_tool_types::resolve_tool_name(name)) {
        return None;
    }
    let pct = input.get(KEY)?.as_u64()?;
    (pct <= 100).then_some(pct.min(99) as u8)
}
