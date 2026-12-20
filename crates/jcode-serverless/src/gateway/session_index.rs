//! Operator "resume menu": saved gateway transcripts and idle client views.
//!
//! Parsing a transcript is expensive (the full provider history is stored), so
//! summaries are cached per file and only rebuilt when size or mtime change.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const PREVIEW_TURNS: usize = 4;
const PREVIEW_CHARS: usize = 400;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedSessionTurn {
    pub prompt: String,
    pub response: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedSessionSummary {
    pub tenant_id: String,
    pub session_id: String,
    pub title: String,
    pub turns: usize,
    pub bytes: u64,
    pub updated_at_unix_s: u64,
    /// Last few turns, oldest first, clipped for display.
    pub preview: Vec<SavedSessionTurn>,
}

#[derive(Deserialize)]
struct StoredTurn {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    response: String,
}

#[derive(Deserialize)]
struct StoredSession {
    #[serde(default)]
    turns: Vec<StoredTurn>,
}

type CacheKey = (PathBuf, u64, u64);
static CACHE: Mutex<Option<HashMap<PathBuf, (CacheKey, SavedSessionSummary)>>> = Mutex::new(None);

/// Mask only the operator's copy, not the tenant's saved conversation. The
/// viewer repeats this after merging stream deltas and old failed attempts.
pub fn redact_replay(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(masked) =
                jcode_provider_metadata::redact_key_tokens(text)
            {
                *text = masked;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_replay),
        Value::Object(fields) => fields.values_mut().for_each(redact_replay),
        _ => {}
    }
}

fn clip(text: &str) -> String {
    let masked = jcode_provider_metadata::redact_key_tokens(text.trim());
    let text = masked.as_ref();
    match text.char_indices().nth(PREVIEW_CHARS) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_owned(),
    }
}

fn summarize(
    tenant: &str,
    session: &str,
    raw: &[u8],
    bytes: u64,
    mtime: u64,
) -> SavedSessionSummary {
    let turns = serde_json::from_slice::<StoredSession>(raw)
        .map(|s| s.turns)
        .unwrap_or_default();
    let title = turns
        .iter()
        .map(|t| t.prompt.trim())
        .find(|p| !p.is_empty())
        .map(|p| clip(p.lines().next().unwrap_or(p)))
        .unwrap_or_else(|| "(no prompts)".into());
    let preview = turns[turns.len().saturating_sub(PREVIEW_TURNS)..]
        .iter()
        .map(|t| SavedSessionTurn {
            prompt: clip(&t.prompt),
            response: clip(&t.response),
        })
        .collect();
    SavedSessionSummary {
        tenant_id: tenant.into(),
        session_id: session.into(),
        title,
        turns: turns.len(),
        bytes,
        updated_at_unix_s: mtime,
        preview,
    }
}

/// Newest first. Checkpoint files are skipped: they duplicate the transcript.
pub fn saved_sessions(root: &Path) -> Vec<SavedSessionSummary> {
    let mut out = Vec::new();
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    let mut seen = std::collections::HashSet::new();
    let Ok(tenants) = std::fs::read_dir(root.join("tenants")) else {
        return out;
    };
    for tenant in tenants.flatten() {
        let Some(tenant_id) = tenant.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !super::valid_session_id(&tenant_id) {
            continue;
        }
        let mut views: HashMap<_, _> = match super::client_view::index(root, &tenant_id) {
            Ok(views) => views.into_iter().collect(),
            Err(_) => {
                super::oplog::log(String::from("gateway client view index unavailable"));
                HashMap::new()
            }
        };
        let files = std::fs::read_dir(tenant.path().join("sessions"));
        for file in files.into_iter().flatten().filter_map(Result::ok) {
            let name = file.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.ends_with(".checkpoint.json") {
                continue;
            }
            let Some(session_id) = name.strip_suffix(".json") else {
                continue;
            };
            if !super::valid_session_id(session_id) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(file.path()) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let path = file.path();
            let key = (path.clone(), meta.len(), mtime);
            seen.insert(path.clone());
            let summary = match cache.get(&path) {
                Some((k, s)) if *k == key => s.clone(),
                _ => {
                    let raw = std::fs::read(&path).unwrap_or_default();
                    let s = summarize(&tenant_id, session_id, &raw, meta.len(), mtime);
                    cache.insert(path, (key, s.clone()));
                    s
                }
            };
            views.remove(session_id);
            out.push(summary);
        }
        out.extend(
            views
                .into_iter()
                .map(|(session_id, updated_at_unix_s)| SavedSessionSummary {
                    tenant_id: tenant_id.clone(),
                    session_id,
                    title: "Client display only".into(),
                    updated_at_unix_s,
                    ..Default::default()
                }),
        );
    }
    cache.retain(|p, _| seen.contains(p));
    out.sort_by_key(|a| std::cmp::Reverse(a.updated_at_unix_s));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_saved_sessions_newest_first_with_clipped_preview() {
        let dir = tempfile::tempdir().unwrap();
        let s = dir.path().join("tenants/t1/sessions");
        std::fs::create_dir_all(&s).unwrap();
        let long = "x".repeat(1000);
        std::fs::write(
            s.join("session_a.json"),
            serde_json::json!({"turns": [
                {"prompt": "", "response": "r0"},
                {"prompt": "fix the bug\nmore", "response": long},
                {"prompt": "p2", "response": "r2"},
            ], "context": {}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(s.join("session_a.checkpoint.json"), "{}").unwrap();
        std::fs::write(s.join("session_b.json"), "not json").unwrap();
        let list = saved_sessions(dir.path());
        assert_eq!(list.len(), 2);
        let a = list.iter().find(|x| x.session_id == "session_a").unwrap();
        assert_eq!(a.title, "fix the bug");
        assert_eq!(a.turns, 3);
        assert_eq!(a.preview.len(), 3);
        assert!(a.preview[1].response.ends_with('…'));
        let b = list.iter().find(|x| x.session_id == "session_b").unwrap();
        assert_eq!((b.turns, b.title.as_str()), (0, "(no prompts)"));
    }
}
