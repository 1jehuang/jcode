//! A legacy viewer may move to a new listener, never move a live owner.
//! Both processes derive the same precondition from disk. The digest carried
//! by Subscribe is a veto, not a grant, a takeover token or a submission.
use super::*;
use sha2::{Digest, Sha256};
use std::path::Path;

fn absent(dir: Option<std::path::PathBuf>, sid: &str) -> Result<()> {
    // A dangling symlink, an unreadable marker, and even this process's PID
    // are not absence. The ordinary stale-PID cleanup policy does not apply.
    let dir = dir.context(UNVERIFIED)?;
    match std::fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if meta.is_dir() => (),
        _ => anyhow::bail!(UNVERIFIED),
    }
    ensure!(
        matches!(std::fs::symlink_metadata(dir.join(sid)), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        UNVERIFIED
    );
    Ok(())
}

impl Recovery {
    /// An older listener can lose its last viewer but retain the dormant
    /// receipt reader for one polling interval (or one outstanding GET).
    /// Subscribing during that interval would strand the pending receipt.
    /// Contention always vetoes migration, even after the reader retires.
    #[cfg(target_os = "linux")]
    pub(crate) async fn waited_for_retiring_reader(sid: &str) -> bool {
        let Some(cursor) = super::super::local_cursor(sid) else {
            return false;
        };
        if !matches!(cursor.fence, Some(Fence::Waiting))
            || cursor.pending.is_none()
            || !cursor.in_current_scope(sid)
            || Self::require_unowned(sid).is_err()
        {
            return false;
        }
        let key = in_flight::HostedTurnKey::for_session(sid);
        if !key.empty_lock_busy() {
            return false;
        }
        if tokio::time::timeout(Duration::from_secs(11), async {
            loop {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if Self::require_unowned(sid).is_err() || !key.empty_lock_busy() {
                    break;
                }
            }
        })
        .await
        .is_err()
        {
            crate::logging::debug("Timed out waiting for the retiring serverless receipt reader");
        }
        true
    }

    pub(crate) fn require_unowned(sid: &str) -> Result<()> {
        ensure!(native_session(sid), UNVERIFIED);
        absent(crate::storage::active_pids_dir(), sid)?;
        absent(crate::storage::streaming_pids_dir(), sid)
    }

    /// Keep the reservation from this check through either the read-only
    /// preflight (client) or presence registration (destination daemon).
    pub(crate) fn for_relay_reload(sid: &str, cwd: &Path) -> Result<(Self, Session, [u8; 32])> {
        Self::require_unowned(sid)?;
        let session = Session::load_for_relay_handoff(sid)?;
        ensure!(
            session.provider_key.as_deref() == Some("serverless")
                && session.runtime.as_deref() == Some("serverless")
                && session.parent_id.is_none()
                && !session.created_from_phone
                && session.working_dir.as_deref().map(Path::new) == Some(cwd)
                && cwd.is_absolute(),
            UNVERIFIED
        );
        let mut reader = Self::open(&session, "serverless")?.context(UNVERIFIED)?;
        ensure!(
            !reader.volatile_only
                && matches!(reader.provider.as_str(), "anthropic" | "openai")
                && matches!(reader.owner.previous(), Ok(None))
                && !reader.interleaves.is_empty()
                && reader.cursor.in_current_scope(sid)
                && reader.cursor.declined.is_none()
                && reader.cursor.refresh.is_none()
                && matches!(reader.cursor.fence, None | Some(Fence::Waiting)),
            UNVERIFIED
        );
        let pending = reader.cursor.pending.as_ref().context(UNVERIFIED)?;
        let index = pending.position(&session)?;
        let row = &session.messages[index];
        ensure!(
            !row.has_context_display_role()
                && !row
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
                && session.model_usage_turn_id.as_deref()
                    == Some(format!("{sid}:{}", row.id).as_str())
                && merge::after_receipts(&session, pending, &reader)?.is_empty(),
            UNVERIFIED
        );
        if let Some(head) = &reader.cursor.head {
            ensure!(
                head.turn_id != pending.turn_id && head.position(&session)? < index,
                UNVERIFIED
            );
        }
        // No saved input is permission to send. Only inert background
        // notices are eligible to be carried over by this handoff.
        crate::soft_interrupt_store::passive_snapshot(sid)?;
        let mut hash = Sha256::new();
        serde_json::to_writer(
            &mut hash,
            &(
                "desktop.relay-reload.v1",
                sid,
                &reader.provider,
                cwd,
                session.is_canary,
                &reader.cursor,
                &reader.interleaves,
                &session.messages,
            ),
        )?;
        reader.recheck_relay(&session)?;
        Ok((reader, session, hash.finalize().into()))
    }

    pub(crate) fn recheck_relay(&mut self, session: &Session) -> Result<()> {
        let sid = &self.session;
        let cursor = super::super::path(sid)?;
        ensure!(
            self.observes(&session.id)
                && writable(session)
                && std::fs::symlink_metadata(&cursor)?.is_file()
                && std::fs::symlink_metadata(cursor.with_extension("interleaves.json"))?.is_file()
                && Cursor::load(sid, self.cursor.scope)? == self.cursor
                && interleaves::Receipts::load(sid, &self.cursor)? == self.interleaves
                && matches!(self.owner.previous(), Ok(None)),
            UNVERIFIED
        );
        Self::require_unowned(sid)
    }

    pub(crate) async fn authenticate_reload(&self, session: &Session) -> Result<String> {
        // Only the gateway can authenticate the inherited grant. Renewal is
        // the existing empty-credentials exchange, not a new vault bootstrap.
        let grant = self.credentials.grant(&self.provider).await?;
        let snapshot = self
            .reader
            .snapshot(&grant, &self.tenant, &self.session, None)
            .await?
            .context(UNVERIFIED)?;
        ensure!(snapshot.provider.is_some(), UNVERIFIED);
        let pending = self.cursor.pending.as_ref().context(UNVERIFIED)?;
        match snapshot.evidence(&self.cursor)? {
            Evidence::Finished => ensure!(
                snapshot.state == State::Ready
                    && snapshot
                        .committed
                        .last()
                        .is_some_and(|c| !c.mobile && c.turn_id == pending.turn_id),
                UNVERIFIED
            ),
            Evidence::Active => ensure!(
                snapshot.active_turn_id.as_ref() == Some(&pending.turn_id)
                    && snapshot.revision.as_ref() == self.cursor.head.as_ref().map(|h| &h.turn_id),
                UNVERIFIED
            ),
            _ => anyhow::bail!(UNVERIFIED),
        }
        ensure!(writable(session), UNVERIFIED);
        Self::require_unowned(&self.session)?;
        Ok(grant)
    }
}
