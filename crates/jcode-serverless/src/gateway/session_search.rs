//! Read-only search over one authenticated account's completed turns. This is
//! deliberately independent of the operator index and local session formats.
use super::valid_session_id;
use crate::{TenantContext, TenantStore};
use anyhow::{Result, ensure};
use jcode_message_types::Role;
use std::time::SystemTime;

#[cfg(all(test, unix))]
mod tests;

/// No grant, configurable path, or caller-selected account crosses into the tool.
#[derive(Clone)]
pub struct HostedSessionSearch {
    store: TenantStore,
    current: String,
}

pub struct SearchTranscript {
    pub id: String,
    pub modified: SystemTime,
    pub model: Option<String>,
    pub messages: Vec<(Role, String)>,
}

impl HostedSessionSearch {
    pub fn bind(ctx: &TenantContext, session: &str) -> Result<Self> {
        ensure!(
            !ctx.tenant_id().is_local()
                && valid_session_id(session)
                && ctx.mobile_workspace(session).is_none(),
            "invalid hosted search scope"
        );
        Ok(Self {
            store: ctx.store().clone(),
            current: session.to_owned(),
        })
    }

    /// Check on every call, including registry clones and nested tools. Only a
    /// *public* session name is compared to the transcript filename below.
    /// Returns true if a resource limit prevented a complete scan.
    pub fn scan(
        &self,
        caller: &str,
        include_current: bool,
        limit: usize,
        visit: impl FnMut(SearchTranscript),
    ) -> Result<bool> {
        ensure!(
            caller == self.store.tenant_id().session_key(&self.current),
            "session search unavailable for this session"
        );
        self.scan_scoped(include_current, limit, visit)
            .map_err(|_| anyhow::anyhow!("hosted session storage unavailable"))
    }

    #[cfg(not(unix))]
    fn scan_scoped(
        &self,
        _include_current: bool,
        _limit: usize,
        _visit: impl FnMut(SearchTranscript),
    ) -> Result<bool> {
        anyhow::bail!("pinned hosted reads require Unix")
    }

    #[cfg(unix)]
    fn scan_scoped(
        &self,
        include_current: bool,
        limit: usize,
        mut visit: impl FnMut(SearchTranscript),
    ) -> Result<bool> {
        use std::io::{ErrorKind, Read};
        // As in mobile history, bound both individual records and total I/O.
        // Exhaustive searches cannot remove these shared-runtime limits.
        const MAX_ENTRIES: usize = 32_768;
        const MAX_RECORD: u64 = 96 * 1024 * 1024;
        let mut remaining = 128 * 1024 * 1024u64;
        let mut truncated = false;
        let dir = match self.store.open_sessions_dir() {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let mut recent = Vec::new();
        for (index, entry) in rustix::fs::Dir::read_from(dir)?.enumerate() {
            if index == MAX_ENTRIES {
                truncated = true;
                break;
            }
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Some(id) = name.strip_suffix(".json").filter(|id| valid_session_id(id)) else {
                continue; // Includes checkpoints, lock files and temporary snapshots.
            };
            if !include_current && id == self.current {
                continue;
            }
            let path = format!("sessions/{id}.json");
            let Ok(file) = self.store.scoped_reader(&path) else {
                continue;
            };
            recent.push((file.metadata()?.modified()?, id.to_owned(), path));
        }
        recent.sort_unstable_by(|a, b| b.cmp(a));
        truncated |= recent.len() > limit;
        for (_, id, path) in recent.into_iter().take(limit) {
            // Revalidate at use, never reopen a directory entry as an ambient
            // path. The descriptor checked for links is the one we read.
            let Ok(file) = self.store.scoped_reader(&path) else {
                continue;
            };
            let meta = file.metadata()?;
            let cap = MAX_RECORD.min(remaining);
            if meta.len() > cap {
                truncated = true;
                continue;
            }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take(cap + 1).read_to_end(&mut bytes)?;
            remaining = remaining.saturating_sub(bytes.len() as u64);
            if bytes.len() as u64 > cap {
                truncated = true;
                continue;
            }
            if let Some(record) = self.project(id, meta.modified()?, &bytes, &mut truncated) {
                drop(bytes);
                visit(record);
            }
        }
        Ok(truncated)
    }

    #[cfg(unix)]
    fn project(
        &self,
        id: String,
        modified: SystemTime,
        bytes: &[u8],
        truncated: &mut bool,
    ) -> Option<SearchTranscript> {
        // Never deserialize system prompts, native context, tool arguments,
        // duplicate relay history, provider credentials or account receipts.
        #[derive(serde::Deserialize)]
        struct Transcript<'a> {
            #[serde(borrow)]
            turns: &'a serde_json::value::RawValue,
            last_served_model: Option<String>,
            tenant_id: Option<String>,
            session_id: Option<String>,
        }
        if !bytes.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        let Ok(saved) = serde_json::from_slice::<Transcript>(bytes) else {
            return None; // Unmanaged uploads need not be transcripts.
        };
        // Legacy uploads may have labels. They can disqualify a record,
        // never supply its identity, root or a path to follow.
        if saved
            .tenant_id
            .is_some_and(|t| t != self.store.tenant_id().as_key())
            || saved.session_id.is_some_and(|s| s != id)
        {
            return None;
        }
        // The large file allowance is for native attachments, not unbounded
        // strings or millions of tiny turns amplified by scoring and context.
        if saved.turns.get().len() > 4 * 1024 * 1024 {
            *truncated = true;
            return None;
        }
        let Ok(turns) = serde_json::from_str::<Vec<super::turns::StoredTurn>>(saved.turns.get())
        else {
            return None;
        };
        let mut messages = Vec::new();
        let omitted = turns.len().saturating_sub(4096);
        *truncated |= omitted != 0;
        for turn in turns.into_iter().skip(omitted) {
            if let Some(text) = jcode_harness_api::transcript::user_prompt_text(&turn.prompt)
                && !text.trim().is_empty()
            {
                messages.push((Role::User, text.to_owned()));
            }
            if !turn.response.trim().is_empty() {
                messages.push((Role::Assistant, turn.response));
            }
        }
        (!messages.is_empty()).then(|| SearchTranscript {
            id,
            modified,
            model: saved
                .last_served_model
                .filter(|m| super::valid_served_model(m)),
            messages,
        })
    }
}
