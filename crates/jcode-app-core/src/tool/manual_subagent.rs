//! Translate the manual subagent command into the shared swarm lifecycle.

use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub fn manual_subagent_input(
    prompt: &str,
    kind: &str,
    model: Option<&str>,
    session_id: Option<&str>,
) -> Result<Value> {
    ensure!(
        matches!(kind, "general" | "general-purpose"),
        "Unsupported subagent type '{kind}'. Use general; named agents are not supported."
    );
    ensure!(
        !prompt.trim().is_empty(),
        "Subagent prompt must not be empty."
    );
    if let Some(session_id) = session_id {
        ensure!(
            !session_id.trim().is_empty(),
            "Subagent continuation session must not be empty."
        );
        return Ok(json!({"action":"message", "to_session":session_id,
            "message":prompt, "delivery":"wake"}));
    }
    let label = prompt
        .split_whitespace()
        .take(4)
        .collect::<Vec<_>>()
        .join(" ");
    Ok(json!({"action":"spawn", "label":label, "prompt":prompt, "model":model}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_subagent_spawns_or_wakes_the_existing_worker() {
        let spawn = manual_subagent_input(
            "Review the current diff and tests",
            "general",
            Some("profile:model"),
            None,
        )
        .unwrap();
        assert_eq!(
            spawn,
            json!({
                "action":"spawn", "label":"Review the current diff",
                "prompt":"Review the current diff and tests", "model":"profile:model"
            })
        );
        let inherited = manual_subagent_input("check", "general-purpose", None, None).unwrap();
        assert!(inherited["model"].is_null());
        assert!(inherited.get("agent").is_none());
        let resume = manual_subagent_input(
            "Also check the tests",
            "general",
            Some("another-model"),
            Some("worker"),
        )
        .unwrap();
        assert_eq!(
            resume,
            json!({
                "action":"message", "to_session":"worker", "delivery":"wake",
                "message":"Also check the tests"
            })
        );
    }

    #[test]
    fn manual_subagent_rejects_unsupported_types_and_empty_inputs() {
        assert!(
            manual_subagent_input("check", "reviewer", None, None)
                .unwrap_err()
                .to_string()
                .contains("Unsupported subagent type")
        );
        assert!(manual_subagent_input(" \n", "general", None, None).is_err());
        assert!(manual_subagent_input("check", "general", None, Some(" ")).is_err());
    }
}
