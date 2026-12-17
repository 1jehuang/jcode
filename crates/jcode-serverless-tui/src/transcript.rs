//! Enter on a session row: fetch the gateway's saved transcript and open it in
//! `jcode replay`, the full read-only jcode TUI.

use anyhow::{Context, Result};
use jcode_serverless::gateway::{
    GatewayStatusSnapshot, OnboardingEvent, SessionUsageSnapshot, TurnLogEntry,
};
use serde_json::{Value, json};

mod attempts;

/// Prefixes of credentials users commonly paste. Matching tokens are masked
/// before the transcript touches local disk or the screen.
const SECRET_PREFIXES: &[&str] = &[
    "jck_live_",
    "jck_",
    "sess-",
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

/// Only the selected session needs a ledger. Refresh it when a live checkpoint
/// changes turns or becomes terminal, not on each streaming delta.
pub(super) struct ReplaySource {
    tenant: String,
    session: String,
    live_start: Option<u64>,
    turns: Vec<TurnLogEntry>,
}

#[derive(Default)]
pub(super) struct SessionInfo {
    usage: Option<SessionUsageSnapshot>,
    onboarding: Vec<OnboardingEvent>,
    workdir: Option<String>,
    working: bool,
}

impl ReplaySource {
    pub(super) fn new(tenant: String, session: String) -> Self {
        Self {
            tenant,
            session,
            live_start: None,
            turns: vec![],
        }
    }

    /// Keep only this row's facts while the polling lock is held.
    pub(super) fn info(&self, snap: Option<&GatewayStatusSnapshot>) -> SessionInfo {
        let Some(snap) = snap else {
            return SessionInfo::default();
        };
        let selected = |t: &str, s: &str| t == self.tenant && s == self.session;
        SessionInfo {
            usage: snap
                .session_usage
                .iter()
                .find(|u| selected(&u.tenant_id, &u.session_id))
                .cloned(),
            onboarding: snap
                .onboarding
                .iter()
                .filter(|o| o.tenant_id == self.tenant)
                .flat_map(|o| &o.events)
                .filter(|e| e.session_id.as_deref() == Some(&self.session))
                .cloned()
                .collect(),
            workdir: snap
                .active_workers
                .iter()
                .find(|w| selected(&w.tenant_id, &w.session_id))
                .and_then(|w| w.workdir.clone()),
            working: snap
                .working_sessions
                .iter()
                .flatten()
                .any(|(t, s)| selected(t, s)),
        }
    }

    pub(super) fn fetch(&mut self, gateway_url: &str, admin_token: Option<&str>) -> Result<Value> {
        let (tenant, session) = (&self.tenant, &self.session);
        let saved: Value = match super::admin_get(
            gateway_url,
            admin_token,
            &format!("/v1/admin/session/{tenant}/{session}"),
            20,
        ) {
            Ok(body) => serde_json::from_slice(&body).context("parse transcript")?,
            // A failed first turn can have diagnostics but no saved messages.
            // Never treat an authorization or transport failure as a missing file.
            Err(e)
                if matches!(
                    e.to_string().trim(),
                    "no saved transcript"
                        | "gateway returned HTTP/1.1 404 Not Found no saved transcript"
                ) =>
            {
                json!({})
            }
            Err(e) => return Err(e.context("fetch transcript")),
        };
        let start = saved["turn_started_at"]
            .as_u64()
            .filter(|_| saved["live_progress"].is_object());
        if start.is_none() || self.live_start != start {
            // Older gateways don't have /turns. Their status and onboarding
            // snapshots can still identify the most recent error.
            if let Some(turns) = super::admin_get(
                gateway_url,
                admin_token,
                &format!("/v1/admin/turns/{tenant}/{session}"),
                5,
            )
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            {
                self.turns = turns;
            }
            self.live_start = start;
        }
        Ok(saved)
    }

    /// Converts a gateway session record into a jcode session file `jcode replay` can load.
    pub(super) fn to_session(
        &self,
        saved: &Value,
        title: &str,
        info: &SessionInfo,
    ) -> Result<Value> {
        let history = ["context", "relay_history"]
            .iter()
            .filter_map(|key| match *key {
                "context" => saved["context"]["history"].as_array(),
                _ => saved["relay_history"].as_array(),
            })
            .find(|h| !h.is_empty())
            .cloned()
            .unwrap_or_else(|| turns_as_messages(saved));
        let mut out = json!({
            "id": self.session,
            "parent_id": null,
            "title": title,
            "runtime": "serverless",
        });
        out["replay_facts"] = json!({
            "live_progress": saved["live_progress"],
            "turn_started_at": saved["turn_started_at"],
        });
        // Older gateways have no active registry marker. Only trust their pending
        // checkpoint when the dashboard also reports this exact session working.
        if saved.get("live_progress").is_none() && saved["in_flight"] == true {
            out["replay_facts"]["pending"] = json!(true);
        }
        apply_live_metadata(&mut out, info);
        let live = out["replay_facts"]["live_progress"].is_object();
        let mut messages = history;
        let events = attempts::merge(&mut messages, &self.turns, info, live);
        anyhow::ensure!(
            !messages.is_empty() || !events.is_empty(),
            "transcript has no messages or recorded errors"
        );
        for (i, m) in messages.iter_mut().enumerate() {
            m["id"] = json!(format!("msg_{i:05}"));
        }
        let mut times = messages.iter().filter_map(attempts::stamp);
        let first = times.next();
        let last = times.next_back().or(first);
        let start = first
            .into_iter()
            .chain(events.first().and_then(attempts::stamp))
            .min()
            .unwrap_or_else(chrono::Utc::now);
        let end = last
            .into_iter()
            .chain(events.last().and_then(attempts::stamp))
            .max()
            .unwrap_or(start);
        out["created_at"] = json!(start);
        out["updated_at"] = json!(end);
        out["messages"] = Value::Array(messages);
        out["replay_events"] = Value::Array(events);
        // Redact across streaming chunk boundaries, not just within each delta.
        if let Some(events) = out["replay_facts"]["live_progress"]
            .get_mut("events")
            .and_then(Value::as_array_mut)
        {
            merge_deltas(events);
        }
        redact(&mut out);
        Ok(out)
    }
}

/// Fills replay header fields the saved transcript does not carry (model,
/// provider, working directory) from the live dashboard snapshot, so `jcode
/// replay` shows what actually served the session instead of a default.
fn apply_live_metadata(file: &mut Value, info: &SessionInfo) {
    let usage = info.usage.as_ref();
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
    set(file, "working_dir", info.workdir.as_deref());
    // Facts `jcode replay` shows on the overscroll line (see ReplayFacts).
    let machine = usage
        .and_then(|u| u.execution_env.clone())
        .unwrap_or_else(|| "serverless".to_owned());
    let facts = &mut file["replay_facts"];
    if facts["pending"] == true && info.working {
        facts["live_progress"] = json!({});
    }
    facts["machine"] = json!(machine);
    facts["cost_usd"] = json!(usage.and_then(|u| u.api_cost_usd));
    facts["input_tokens"] = json!(usage.and_then(|u| u.input_tokens));
    facts["output_tokens"] = json!(usage.and_then(|u| u.output_tokens));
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

fn merge_deltas(events: &mut Vec<Value>) {
    let mut merged: Vec<Value> = Vec::new();
    for event in events.drain(..) {
        let key = match event["kind"].as_str() {
            Some("text" | "reasoning") => "text",
            Some("tool_input") => "delta",
            _ => {
                merged.push(event);
                continue;
            }
        };
        if let Some(last) = merged.last_mut()
            && last["kind"] == event["kind"]
            && last["id"] == event["id"]
            && let Value::String(text) = &mut last[key]
            && let Some(delta) = event[key].as_str()
        {
            text.push_str(delta);
        } else {
            merged.push(event);
        }
    }
    *events = merged;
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

/// Keep the admin credential in the dashboard. The child only sees redacted
/// snapshots, atomically replaced while the selected turn is running.
pub(super) fn replay(
    session: &Value,
    session_id: &str,
    mut refresh: impl FnMut() -> Result<Value> + Send + 'static,
) -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "jcode-serverless-tui-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    let path = dir.join(format!("{session_id}.json"));
    let result = (|| -> Result<()> {
        std::fs::write(&path, serde_json::to_vec(session)?)?;
        let mut cmd = jcode_env::command("jcode");
        cmd.env_remove("JCODE_ADMIN_TOKEN");
        cmd.args(["replay", "--speed", "1000000"]).arg(&path);
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        if session["replay_facts"]["live_progress"].is_object() {
            let update = dir.join("latest.json");
            cmd.env("JCODE_REPLAY_UPDATE_FILE", &update);
            let mut previous = Some((
                session["replay_facts"]["turn_started_at"].as_u64(),
                session["replay_facts"]["live_progress"]["seq"].as_u64(),
            ));
            std::thread::spawn(move || {
                let tmp = update.with_extension("tmp");
                while matches!(
                    stopped.recv_timeout(std::time::Duration::from_secs(2)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    let Ok(next) = refresh() else { continue };
                    let live = &next["replay_facts"]["live_progress"];
                    let key = (
                        next["replay_facts"]["turn_started_at"].as_u64(),
                        live["seq"].as_u64(),
                    );
                    if live.is_object() && previous == Some(key) {
                        continue;
                    }
                    let Ok(bytes) = serde_json::to_vec(&next) else {
                        continue;
                    };
                    if std::fs::write(&tmp, bytes)
                        .and_then(|_| std::fs::rename(&tmp, &update))
                        .is_err()
                        || !live.is_object()
                    {
                        break;
                    }
                    previous = Some(key);
                }
            });
        }
        let status = cmd.status().context("launch `jcode replay`")?;
        drop(stop);
        anyhow::ensure!(status.success(), "`jcode replay` exited with {status}");
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_session(saved: &Value, session: &str, title: &str) -> Result<Value> {
        ReplaySource::new("t".into(), session.into()).to_session(
            saved,
            title,
            &SessionInfo::default(),
        )
    }

    #[test]
    fn live_turn_is_redacted_across_chunks_and_survives_metadata() {
        let saved = json!({"relay_history":[{"role":"user", "content":[]}], "live_progress":{"seq":3,"events":[
            {"kind":"text","text":"key sk-"}, {"kind":"text","text":"abcdef0123456789"},
            {"kind":"tool_start", "id":"a", "name":"bash"}
        ]}});
        let mut file = to_session(&saved, "s", "title").unwrap();
        apply_live_metadata(&mut file, &SessionInfo::default());
        let events = &file["replay_facts"]["live_progress"]["events"];
        assert_eq!(events[0]["text"], "key sk-[redacted]");
        assert_eq!(events[1]["name"], "bash");
    }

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
        apply_live_metadata(
            &mut file,
            &ReplaySource::new("t".into(), "s".into()).info(Some(&snap)),
        );
        assert_eq!(file["model"], "gpt-5.6-luna");
        assert_eq!(file["provider_key"], "openai");
        assert_eq!(file["working_dir"], "/root");
        let mut other = json!({"id": "x"});
        apply_live_metadata(
            &mut other,
            &ReplaySource::new("t".into(), "x".into()).info(Some(&snap)),
        );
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
