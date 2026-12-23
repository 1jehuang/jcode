//! Validate the entire local/remote suffix before adding a single row. A
//! divergent tail is not a draft to upload, truncate or replace with phone data.
use super::{Anchor, Commit, Recovery, UNVERIFIED, interleaves};
use crate::message::{ContentBlock, Role};
use crate::session::{Session, StoredMessage};
use anyhow::{Context, Result, ensure};

fn row(turn: &str, role: Role, text: &str) -> StoredMessage {
    let id = match role {
        Role::User => format!("message_hosted_{turn}_prompt"),
        Role::Assistant => super::super::reply_id(turn),
    };
    StoredMessage {
        id,
        role,
        display_role: None,
        timestamp: Some(chrono::Utc::now()),
        tool_duration_ms: None,
        token_usage: None,
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
            cache_control: None,
        }]
        .into(),
    }
}

// A relay checkpoints complete tool rounds before the final answer. Never
// discard the original receipts or count a tool call as a terminal response.
pub(super) fn after_receipts<'a>(
    session: &'a Session,
    pending: &Anchor,
    recovery: &Recovery,
) -> Result<&'a [StoredMessage]> {
    let index = pending.position(session)?;
    ensure!(session.messages[index].role == Role::User, UNVERIFIED);
    let mut tail = &session.messages[index + 1..];
    let mut confirmed = recovery.interleaves.iter();
    loop {
        // The relay also journals machine notices between rounds. Preserve
        // them in place. Never infer their provenance from the message text.
        while let [notice, rest @ ..] = tail
            && notice.role == Role::User
            && notice.has_context_display_role()
            && matches!(&notice.content[..], [ContentBlock::Text { .. }])
        {
            tail = rest;
        }
        // A user row, even between successful tools, is *not* a receipt
        // unless this exact submission witnessed the injection. Do not
        // reinterpret a legacy prompt or a held follow-up by its text.
        if let [row, rest @ ..] = tail
            && row.role == Role::User
        {
            let proof = confirmed.next().context(UNVERIFIED)?;
            let position = session.messages.len() - tail.len();
            ensure!(
                *proof
                    == interleaves::fingerprint(
                        &recovery.cursor.scope,
                        pending,
                        session,
                        index,
                        position
                    )?
                    && session.messages.iter().filter(|m| m.id == row.id).count() == 1,
                UNVERIFIED
            );
            tail = rest;
            continue;
        }
        if let [calls, results, rest @ ..] = tail
            && calls.role == Role::Assistant
            && results.role == Role::User
            && calls
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
        {
            let mut ids = calls.content.iter().filter_map(|b| match b {
                ContentBlock::ToolUse { id, .. } => Some(id),
                _ => None,
            });
            for block in results.content.iter() {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                    ensure!(
                        !tool_use_id.is_empty() && ids.next() == Some(tool_use_id),
                        UNVERIFIED
                    );
                }
            }
            ensure!(ids.next().is_none(), UNVERIFIED);
            tail = rest;
        } else {
            ensure!(confirmed.next().is_none(), UNVERIFIED);
            return Ok(tail);
        }
    }
}

pub(super) fn plan(
    session: &Session,
    anchor: &Anchor,
    recovery: &Recovery,
    commits: &[Commit],
) -> Result<(Vec<StoredMessage>, Anchor)> {
    let pending = recovery.cursor.pending.is_some();
    let declined = recovery.cursor.declined.as_deref();
    let offset = commits
        .iter()
        .position(|c| c.turn_id == anchor.turn_id)
        .context(UNVERIFIED)?;
    let (first, later) = commits[offset..].split_first().context(UNVERIFIED)?;
    ensure!(later.iter().all(|c| c.mobile), UNVERIFIED);
    let mut tail = if pending {
        ensure!(!first.mobile, UNVERIFIED);
        after_receipts(session, anchor, recovery)?
    } else {
        let index = anchor.position(session)?;
        let saved = &session.messages[index];
        ensure!(
            saved.role == Role::Assistant || session.has_omitted_response_after(&saved.id),
            UNVERIFIED
        );
        &session.messages[index + 1..]
    };
    // The gateway refused this exact input before admission. Keep its local
    // echo and any attachments in place. Only the verified phone pairs follow.
    if let Some(id) = declined {
        let (saved, rest) = tail.split_first().context(UNVERIFIED)?;
        ensure!(saved.id == id && saved.role == Role::User, UNVERIFIED);
        tail = rest;
    }
    let mut rows = Vec::new();
    let mut head = anchor.clone();
    let mut include = |commit: &Commit, role: Role, text: &str| -> Result<()> {
        let next = row(&commit.turn_id, role, text);
        head = Anchor {
            turn_id: commit.turn_id.clone(),
            message_id: next.id.clone(),
        };
        if let Some((saved, rest)) = tail.split_first() {
            // Only exact IDs establish identity. The additional content check
            // detects divergent edits, including a locally modified reply.
            ensure!(
                saved.id == next.id
                    && saved.role == next.role
                    && saved.content[..] == next.content[..]
                    && saved.display_role.is_none(),
                UNVERIFIED
            );
            tail = rest;
        } else {
            ensure!(
                !session
                    .messages
                    .iter()
                    .any(|existing| existing.id == next.id),
                UNVERIFIED
            );
            rows.push(next);
        }
        Ok(())
    };
    if pending {
        include(first, Role::Assistant, &first.response)?;
    }
    for commit in later {
        include(commit, Role::User, &commit.prompt)?;
        include(commit, Role::Assistant, &commit.response)?;
    }
    ensure!(
        tail.is_empty() || (!pending && declined.is_none() && later.is_empty()),
        UNVERIFIED
    );
    Ok((rows, head))
}
