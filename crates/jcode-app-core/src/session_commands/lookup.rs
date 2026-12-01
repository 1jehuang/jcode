//! Purpose: Resolve a session by exact ID or exact sanitized title on the owning host, returning candidates instead of guessing.
//! Invariants: Read-only; never completes pending rewind recovery or writes metadata; an exact valid ID wins over titles; duplicates are reported, never ranked into a single match.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/session_commands/lookup.rs
//! ├── crates/jcode-app-core/src/session_commands/export.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_commands/service_tests.rs
//! └── crates/jcode-app-core/src/session_commands/services.rs

use crate::session::Session;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::path::Path;

/// One possible target. `title` is the sanitized display title, safe for labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LookupCandidate {
    pub session_id: String,
    pub title: Option<String>,
    pub saved: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LookupOutcome {
    /// `skipped` counts unreadable or recovery-pending snapshots; a nonzero value
    /// means another session with the same title may exist.
    Found {
        by: &'static str,
        session: LookupCandidate,
        skipped: usize,
    },
    Ambiguous {
        candidates: Vec<LookupCandidate>,
        skipped: usize,
    },
    NotFound {
        skipped: usize,
    },
    InvalidQuery,
}

/// Stable, idempotent title normalization: controls and invisible bidi/format
/// characters become spaces, whitespace runs collapse, ends are trimmed. Other
/// Unicode (including emoji ZWJ sequences) is preserved and case is significant.
pub fn sanitize_title(title: &str) -> String {
    let replaced: String = title
        .chars()
        .map(|c| {
            let invisible = matches!(c,
                '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
                | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
            if c.is_control() || invisible { ' ' } else { c }
        })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id.ends_with(".rewind-pending")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

fn candidate(session: &Session) -> LookupCandidate {
    LookupCandidate {
        session_id: session.id.clone(),
        title: session
            .display_title()
            .map(sanitize_title)
            .filter(|t| !t.is_empty()),
        saved: session.saved,
        updated_at: session.updated_at,
    }
}

/// Load only snapshot metadata. A pending rewind would be completed (written) by
/// any loader, so such sessions are skipped to keep lookup strictly read-only.
fn load_stub(sessions_dir: &Path, id: &str) -> Option<Session> {
    let pending = sessions_dir.join(format!("{id}.rewind-pending.json"));
    if pending.exists() {
        return None;
    }
    Session::load_startup_stub(id).ok()
}

/// Searches the active `JCODE_HOME` session store.
// shortcut: scans and parses every snapshot header per call; add a title index when archives make this slow.
pub fn lookup_session(query: &str) -> anyhow::Result<LookupOutcome> {
    let sessions_dir = &crate::storage::jcode_dir()?.join("sessions");
    let raw = query.trim();
    if valid_session_id(raw) && sessions_dir.join(format!("{raw}.json")).is_file() {
        return Ok(match load_stub(sessions_dir, raw) {
            Some(session) => LookupOutcome::Found {
                by: "id",
                session: candidate(&session),
                skipped: 0,
            },
            None => LookupOutcome::NotFound { skipped: 1 },
        });
    }
    let wanted = sanitize_title(query);
    if wanted.is_empty() {
        return Ok(LookupOutcome::InvalidQuery);
    }
    let entries = match std::fs::read_dir(sessions_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LookupOutcome::NotFound { skipped: 0 });
        }
        Err(error) => return Err(error.into()),
    };
    let (mut matches, mut skipped) = (Vec::new(), 0);
    for entry in entries {
        let name = entry?.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        if !valid_session_id(id) {
            continue;
        }
        match load_stub(sessions_dir, id) {
            Some(session) => {
                let found = candidate(&session);
                if found.title.as_deref() == Some(wanted.as_str()) {
                    matches.push(found);
                }
            }
            None => skipped += 1,
        }
    }
    matches.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    Ok(match matches.len() {
        0 => LookupOutcome::NotFound { skipped },
        1 => LookupOutcome::Found {
            by: "title",
            session: matches.remove(0),
            skipped,
        },
        _ => LookupOutcome::Ambiguous {
            candidates: matches,
            skipped,
        },
    })
}
