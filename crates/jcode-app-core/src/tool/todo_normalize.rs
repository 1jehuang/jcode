use anyhow::{Result, bail};
use serde_json::{Value, json};

/// Leniently normalize raw todo-tool arguments before strict deserialization.
///
/// Some providers (notably Claude tool calling) intermittently emit tool
/// arguments as JSON *strings* instead of native types: the whole `todos`
/// array as one stringified JSON blob, individual items as stringified
/// objects, or numeric fields like `confidence` as `"90"`. Strict
/// `serde_json::from_value` rejects these with `invalid type: string ...`,
/// failing the entire call (issue #357; same provider quirk as #106).
pub(super) fn normalize_todo_input(mut input: Value) -> Value {
    let Some(obj) = input.as_object_mut() else {
        return input;
    };
    if let Some(plan) = obj.get_mut("plan") {
        if let Value::String(raw) = plan {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                *plan = Value::Null;
            } else if let Ok(parsed @ (Value::Object(_) | Value::Null)) =
                serde_json::from_str::<Value>(trimmed)
            {
                *plan = parsed;
            }
        }
        if let Some(fields) = plan.as_object_mut() {
            for key in [
                "alignment_score",
                "user_intention_alignment",
                "understands_user_intent",
            ] {
                if let Some(value) = fields.get_mut(key) {
                    coerce_empty_string_to_null(value);
                }
            }
        }
    }
    for key in ["todos", "goals", "future_work"] {
        let Some(entries) = obj.get_mut(key) else {
            continue;
        };

        // Whole array sent as a stringified JSON blob.
        if let Value::String(raw) = entries {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                *entries = Value::Null;
            } else if let Ok(parsed @ (Value::Array(_) | Value::Null)) =
                serde_json::from_str::<Value>(trimmed)
            {
                *entries = parsed;
            }
        }

        if let Value::Array(items) = entries {
            for item in items.iter_mut() {
                // Individual item sent as a stringified JSON object.
                if let Value::String(raw) = item
                    && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(raw.trim())
                {
                    *item = parsed;
                }
                let Some(fields) = item.as_object_mut() else {
                    continue;
                };
                if key == "todos"
                    && let Some(Value::String(status)) = fields.get_mut("status")
                    && let Some(canonical) = crate::todo::canonical_todo_status(status)
                {
                    *status = canonical.to_string();
                }
                for key in [
                    "confidence",
                    "completion_confidence",
                    "alignment_score",
                    "user_intention_alignment",
                    "closed_feedback_loop",
                    // Pre-rename aliases; some prompts and replayed transcripts
                    // still carry the old keys.
                    "hill_climbability",
                    "end_to_end_ownership",
                    "delivery_state",
                    "verification_state",
                    "feedback_loop_relevance",
                    "feedback_loop_coverage",
                    "feedback_loop_traceability",
                    "difficulty",
                    "autonomy",
                ] {
                    if let Some(value) = fields.get_mut(key) {
                        coerce_empty_string_to_null(value);
                    }
                }
            }
        }
    }
    input
}

/// Coerce an empty or whitespace-only string to `null` so an omitted-but-sent
/// assessment reads as absent. Numeric legacy scores (ints, floats, numeric
/// strings) are handled by the semantic-state deserializers themselves, so no
/// numeric coercion is needed here anymore.
fn coerce_empty_string_to_null(value: &mut Value) {
    if let Value::String(raw) = value
        && raw.trim().is_empty()
    {
        *value = Value::Null;
    }
}

/// Resolve the item pause fields at the tool boundary. `waiting_on` arrives as
/// `{ids, reason}` (a bare ID list is still accepted) and is stored as the ID
/// list plus `waiting_reason`. Items have no block of their own, so the removed
/// blocker fields are rejected with the replacement spelled out.
pub(super) fn normalize_item_pauses(input: &mut Value) -> Result<()> {
    let Some(obj) = input.as_object_mut() else {
        return Ok(());
    };
    for key in ["update", "add", "todos"] {
        let Some(items) = obj.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items {
            let Some(fields) = item.as_object_mut() else {
                continue;
            };
            for removed in ["external_blocker", "completely_blocked"] {
                if fields.get(removed).is_some_and(|value| !value.is_null()) {
                    bail!(
                        "{removed} was removed: todos cannot be blocked. Use waiting_on for \
                         running tasks or other agents, requires_user_auth when the step needs a login \
                         or credential only the user has, or the goal's cannot_complete when the goal \
                         is impossible. Otherwise keep working."
                    );
                }
                fields.remove(removed);
            }
            let Some(waiting) = fields.get_mut("waiting_on") else {
                continue;
            };
            if let Value::String(raw) = waiting
                && let Ok(parsed @ (Value::Object(_) | Value::Array(_) | Value::Null)) =
                    serde_json::from_str::<Value>(raw.trim())
            {
                *waiting = parsed;
            }
            // Writing `{ids, reason}` replaces the reason. A bare list is
            // either a model write without a reason (clears it) or an already
            // normalized item, whose resolved reason must survive a second pass.
            match waiting {
                Value::Object(wait) => {
                    let reason = wait
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| json!(reason));
                    *waiting = wait.remove("ids").unwrap_or(Value::Null);
                    fields.insert("waiting_reason".into(), reason.unwrap_or(Value::Null));
                }
                _ => {
                    fields.entry("waiting_reason").or_insert(Value::Null);
                }
            }
        }
    }
    Ok(())
}
