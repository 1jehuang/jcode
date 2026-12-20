use super::{HashMap, LazyLock, StdRwLock, Value};

/// Whether a tool call opted in to receiving an oversized (truncated) result.
///
/// Read straight off the raw input rather than each tool's typed args, so every
/// tool honors the flag without having to declare it. Tools deserialize their
/// own args with `#[serde(default)]` fields and ignore unknown keys, so an extra
/// key here is inert for the tool itself.
///
/// Only a real JSON `true` counts. A string `"true"` is also accepted because
/// models routinely stringify booleans, but anything else (including `1`) is
/// treated as absent: accidentally spending the remaining context window should
/// take an unambiguous yes.
pub(super) fn accepts_large_output(input: &Value) -> bool {
    // The key is not in any schema (that would cost tokens on every request);
    // the refusal message names it.
    match input.get(jcode_tool_core::ACCEPT_LARGE_OUTPUT_KEY) {
        Some(Value::Bool(accepted)) => *accepted,
        Some(Value::String(raw)) => raw.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// Leading text of the message that replaces a withheld result.
pub(super) const OUTPUT_WITHHELD_MARKER: &str = "⚠️ OUTPUT WITHHELD";

/// The call each session most recently had withheld, so repeating it accepts
/// the cost.
///
/// Strict-schema providers cannot send a key the schema does not declare, so
/// the flag alone would leave them with no way to opt in. An immediate,
/// identical repeat is an equally unambiguous yes and needs no schema.
static WITHHELD_CALLS: LazyLock<StdRwLock<HashMap<String, Vec<u64>>>> =
    LazyLock::new(|| StdRwLock::new(HashMap::new()));

/// Withheld calls remembered per session. A batch can have several sub-calls
/// withheld at once, so one slot is not enough.
const WITHHELD_CALLS_PER_SESSION: usize = 8;

/// True when this call repeats one that was withheld for the session. The
/// record is consumed, so each refusal buys exactly one accepted repeat.
pub(super) fn take_repeated_withheld_call(session_id: &str, key: u64) -> bool {
    let mut calls = WITHHELD_CALLS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(keys) = calls.get_mut(session_id) else {
        return false;
    };
    let Some(position) = keys.iter().position(|seen| *seen == key) else {
        return false;
    };
    keys.remove(position);
    if keys.is_empty() {
        calls.remove(session_id);
    }
    true
}

pub(super) fn remember_withheld_call(session_id: &str, key: u64) {
    let mut calls = WITHHELD_CALLS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Bound the map so abandoned sessions cannot grow it without limit.
    if calls.len() >= 4096 && !calls.contains_key(session_id) {
        calls.clear();
    }
    let keys = calls.entry(session_id.to_string()).or_default();
    keys.retain(|seen| *seen != key);
    if keys.len() >= WITHHELD_CALLS_PER_SESSION {
        keys.remove(0);
    }
    keys.push(key);
}
