//! Per-session provenance for the phone's Git card. Consume messages already
//! loaded for sync, not another checkout or another copy of the on-disk log.
use super::{ContentBlock, Session};
use jcode_core::git_receipt;
use std::collections::VecDeque;
use std::sync::Mutex;

// Only hashes and pending call IDs are retained. The Git sample itself is
// shared across sessions in a worktree and must never carry this state.
static RECENT: Mutex<VecDeque<(String, Evidence)>> = Mutex::new(VecDeque::new());

#[derive(Default)]
struct Evidence {
    count: usize,
    pending: VecDeque<String>,
    hashes: VecDeque<String>,
}

impl Evidence {
    fn record(&mut self, block: &ContentBlock) {
        match block {
            ContentBlock::ToolUse {
                id, name, input, ..
            } if matches!(name.as_str(), "bash" | "shell" | "exec_command")
                && id.len() <= 256
                && input
                    .get("command")
                    .or_else(|| input.get("cmd"))
                    .and_then(|s| s.as_str())
                    .is_some_and(git_receipt::creates_commit) =>
            {
                self.pending.push_back(id.clone());
                if self.pending.len() > 32 {
                    self.pending.pop_front();
                }
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } if !self.pending.is_empty() => {
                let Some(index) = self.pending.iter().position(|id| id == tool_use_id) else {
                    return;
                };
                self.pending.remove(index);
                if *is_error == Some(true) {
                    return;
                }
                for hash in git_receipt::hashes(content) {
                    self.hashes.push_back(hash.to_owned());
                    if self.hashes.len() > 64 {
                        self.hashes.pop_front();
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) const OBSERVATION_ROWS: usize = 2048;

pub(super) fn observe(session: &Session, count: usize, loaded_snapshot: bool) {
    let Ok(mut cache) = RECENT.lock() else { return };
    let prior = cache
        .iter()
        .position(|(id, _)| *id == session.id)
        .and_then(|i| cache.remove(i));
    drop(cache);
    // A full load replaces all previous evidence. A journal suffix can only
    // extend the precise sequence boundary it was validated against.
    let mut evidence = prior
        .filter(|(_, e)| {
            !loaded_snapshot && e.count > 0 && e.count + session.messages.len() == count
        })
        .map_or_else(Evidence::default, |(_, e)| e);
    for message in session.messages.iter().rev().take(OBSERVATION_ROWS).rev() {
        if message.timestamp.is_some_and(|t| t < session.created_at) {
            continue;
        }
        for block in message.content.iter() {
            evidence.record(block);
        }
    }
    evidence.count = count;
    if (!evidence.hashes.is_empty() || !evidence.pending.is_empty())
        && let Ok(mut cache) = RECENT.lock()
    {
        cache.push_back((session.id.clone(), evidence));
        if cache.len() > 256 {
            cache.pop_front();
        }
    }
}

pub(crate) fn receipts(id: &str) -> VecDeque<String> {
    // Never block the runner heartbeat for optional attribution.
    let Ok(cache) = RECENT.try_lock() else {
        return VecDeque::new();
    };
    cache
        .iter()
        .find(|(key, _)| key == id)
        .map_or_else(VecDeque::new, |(_, evidence)| evidence.hashes.clone())
}

#[test]
fn creation_evidence_survives_partial_journal_and_resets_on_rewrite() {
    use crate::message::Role;
    let mut chat = Session::create_with_id("commit-source".into(), None, None);
    let call = |id: &str, command: &str| ContentBlock::ToolUse {
        id: id.to_owned(),
        name: "bash".into(),
        input: serde_json::json!({"command": command}),
        thought_signature: None,
    };
    let result = |id: &str, hash: &str, error| ContentBlock::ToolResult {
        tool_use_id: id.to_owned(),
        content: format!("[main {hash}] Check title"),
        is_error: Some(error),
    };
    chat.add_message(
        Role::Assistant,
        vec![
            call("a", "git -C repo commit -m test"),
            call("b", "git log"),
            call("c", "git commit -m no"),
        ],
    );
    observe(&chat, 1, true);
    chat.messages.clear();
    chat.add_message(
        Role::User,
        vec![
            result("a", "aabbccd", false),
            result("b", "ccccccc", false),
            result("c", "ddddddd", true),
        ],
    );
    observe(&chat, 2, false);
    assert_eq!(receipts(&chat.id), ["aabbccd"]);
    assert!(receipts("other-session").is_empty());
    // The last observation window of a replacement snapshot can look like a
    // suffix by count, but it must not preserve receipts from the old file.
    observe(&chat, 3, true);
    assert!(receipts(&chat.id).is_empty());
    observe(&chat, 1, true);
    assert!(receipts(&chat.id).is_empty());
}
