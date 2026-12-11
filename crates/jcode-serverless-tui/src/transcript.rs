//! Enter on a session row: fetch the gateway's saved transcript and open it in
//! `jcode replay`, the full read-only jcode TUI.

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// Prefixes of credentials users commonly paste. Matching tokens are masked
/// before the transcript touches local disk or the screen.
const SECRET_PREFIXES: &[&str] = &[
    "jck_live_",
    "sk-ant-",
    "sk-proj-",
    "sk-or-",
    "sk-",
    "ghp_",
    "gho_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
];

pub(super) fn fetch(
    gateway_url: &str,
    admin_token: Option<&str>,
    tenant: &str,
    session: &str,
) -> Result<Value> {
    let body = super::admin_get(
        gateway_url,
        admin_token,
        &format!("/v1/admin/session/{tenant}/{session}"),
        20,
    )
    .context("fetch transcript")?;
    serde_json::from_slice(&body).context("parse transcript")
}

/// Converts a gateway session record into a jcode session file `jcode replay` can load.
pub(super) fn to_session(saved: &Value, session: &str, title: &str) -> Result<Value> {
    let history = ["context", "relay_history"]
        .iter()
        .filter_map(|key| match *key {
            "context" => saved["context"]["history"].as_array(),
            _ => saved["relay_history"].as_array(),
        })
        .find(|h| !h.is_empty())
        .cloned()
        .unwrap_or_else(|| turns_as_messages(saved));
    anyhow::ensure!(!history.is_empty(), "transcript has no messages");
    let messages: Vec<Value> = history
        .into_iter()
        .enumerate()
        .map(|(i, mut m)| {
            m["id"] = json!(format!("msg_{i:05}"));
            m
        })
        .collect();
    let stamp = |m: Option<&Value>| {
        m.and_then(|m| m["timestamp"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339())
    };
    let mut out = json!({
        "id": session,
        "parent_id": null,
        "title": title,
        "created_at": stamp(messages.first()),
        "updated_at": stamp(messages.last()),
        "messages": messages,
        "runtime": "serverless",
    });
    redact(&mut out);
    Ok(out)
}

/// Fills replay header fields the saved transcript does not carry (model,
/// provider, working directory) from the live dashboard snapshot, so `jcode
/// replay` shows what actually served the session instead of a default.
pub(super) fn apply_live_metadata(
    file: &mut Value,
    snap: &jcode_serverless::gateway::GatewayStatusSnapshot,
    tenant: &str,
    session: &str,
) {
    let usage = snap
        .session_usage
        .iter()
        .find(|u| u.tenant_id == tenant && u.session_id == session);
    let set = |file: &mut Value, key: &str, value: Option<&str>| {
        if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty())
            && file[key].as_str().is_none_or(str::is_empty)
        {
            file[key] = json!(v);
        }
    };
    set(file, "model", usage.and_then(|u| u.model.as_deref()));
    set(
        file,
        "provider_key",
        usage.and_then(|u| u.provider.as_deref()),
    );
    let workdir = snap
        .active_workers
        .iter()
        .find(|w| w.tenant_id == tenant && w.session_id == session)
        .and_then(|w| w.workdir.as_deref());
    set(file, "working_dir", workdir);
    // Facts `jcode replay` shows on the overscroll line (see ReplayFacts).
    let machine = usage
        .and_then(|u| u.execution_env.clone())
        .unwrap_or_else(|| "serverless".to_owned());
    file["replay_facts"] = json!({
        "machine": machine,
        "cost_usd": usage.and_then(|u| u.api_cost_usd),
        "input_tokens": usage.and_then(|u| u.input_tokens),
        "output_tokens": usage.and_then(|u| u.output_tokens),
    });
}

/// Older records only kept prompt/response text per turn.
fn turns_as_messages(saved: &Value) -> Vec<Value> {
    let text =
        |role: &str, t: &str| json!({"role": role, "content": [{"type": "text", "text": t}]});
    saved["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|turn| {
            [("user", "prompt"), ("assistant", "response")]
                .into_iter()
                .filter_map(|(role, key)| turn[key].as_str().map(|t| text(role, t)))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn redact(v: &mut Value) {
    match v {
        Value::String(s) => {
            if SECRET_PREFIXES.iter().any(|p| s.contains(p)) {
                *s = redact_str(s);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        Value::Object(o) => o.values_mut().for_each(redact),
        _ => {}
    }
}

fn redact_str(s: &str) -> String {
    let token_char = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some((at, prefix)) = SECRET_PREFIXES
        .iter()
        .filter_map(|p| rest.find(p).map(|i| (i, *p)))
        .min_by_key(|(i, p)| (*i, std::cmp::Reverse(p.len())))
    {
        // Only mask at a token boundary so words like "task-" stay intact.
        let boundary = rest[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !token_char(c));
        let tail = &rest[at + prefix.len()..];
        let len = tail.find(|c: char| !token_char(c)).unwrap_or(tail.len());
        out.push_str(&rest[..at]);
        if boundary && len >= 12 {
            out.push_str(prefix);
            out.push_str("[redacted]");
        } else {
            out.push_str(&rest[at..at + prefix.len() + len]);
        }
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// Writes the session to a private temp file and runs `jcode replay` on it.
/// The caller must have released the terminal.
pub(super) fn replay(session: &Value, session_id: &str) -> Result<()> {
    let dir = std::env::temp_dir().join(format!("jcode-serverless-tui-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join(format!("{session_id}.json"));
    std::fs::write(&path, serde_json::to_vec(session)?)?;
    let status = jcode_env::command("jcode")
        .args(["replay", "--speed", "1000000"])
        .arg(&path)
        .status()
        .context("launch `jcode replay`");
    let _ = std::fs::remove_dir_all(&dir);
    let status = status?;
    anyhow::ensure!(status.success(), "`jcode replay` exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_history_and_masks_pasted_keys() {
        let saved = json!({
            "turns": [],
            "context": {"history": [
                {"role": "user", "content": [{"type": "text", "text": "key jck_live_abcdef0123456789xyz ok"}], "timestamp": "2026-12-09T07:46:33Z"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "bash", "input": {"command": "ls"}}]}
            ]},
            "relay_history": []
        });
        let out = to_session(&saved, "session_x", "a@b.c").unwrap();
        assert_eq!(out["messages"][1]["id"], "msg_00001");
        assert_eq!(out["created_at"], "2026-12-09T07:46:33Z");
        assert_eq!(
            out["messages"][0]["content"][0]["text"],
            "key jck_live_[redacted] ok"
        );
        assert_eq!(out["messages"][1]["content"][0]["name"], "bash");
    }

    #[test]
    fn live_metadata_fills_model_provider_and_workdir() {
        let mut snap = super::super::demo_snapshot();
        snap.session_usage = vec![jcode_serverless::gateway::SessionUsageSnapshot {
            tenant_id: "t".into(),
            session_id: "s".into(),
            provider: Some("openai".into()),
            model: Some("gpt-5.6-luna".into()),
            ..Default::default()
        }];
        let mut worker = snap.active_workers[0].clone();
        worker.tenant_id = "t".into();
        worker.session_id = "s".into();
        worker.workdir = Some("/root".into());
        snap.active_workers = vec![worker];
        let mut file = json!({"id": "s"});
        apply_live_metadata(&mut file, &snap, "t", "s");
        assert_eq!(file["model"], "gpt-5.6-luna");
        assert_eq!(file["provider_key"], "openai");
        assert_eq!(file["working_dir"], "/root");
        let mut other = json!({"id": "x"});
        apply_live_metadata(&mut other, &snap, "t", "x");
        assert!(other.get("model").is_none());
    }

    #[test]
    fn falls_back_to_turn_text_and_leaves_ordinary_words() {
        let saved = json!({"turns": [{"prompt": "fix sk-short and task-sk-0123456789abcdef", "response": "done"}]});
        let out = to_session(&saved, "s", "t").unwrap();
        assert_eq!(out["messages"].as_array().unwrap().len(), 2);
        assert_eq!(
            out["messages"][0]["content"][0]["text"],
            "fix sk-short and task-sk-0123456789abcdef"
        );
        assert!(to_session(&json!({}), "s", "t").is_err());
    }
}
