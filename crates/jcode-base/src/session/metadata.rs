//! Purpose: Commit session bookmark, title and planning metadata with truthful persistence receipts.
//! Invariants: Rejected writes restore live metadata; accepted journal writes retain committed state and report checkpoint maintenance warnings.
//! Outbound module/file tree:
//! crates/jcode-base/src/session/metadata.rs
//! ├── crates/jcode-base/src/session.rs
//! ├── crates/jcode-base/src/session/journal.rs
//! ├── crates/jcode-base/src/session/metadata_tests.rs
//! ├── crates/jcode-base/src/util.rs
//! └── external: anyhow [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/session/metadata.rs
//! └── crates/jcode-app-core/src/session_commands/metadata.rs
use super::{EnvSnapshot, Session};

/// Persistence uses existing fast writes, without a power-loss fsync guarantee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataCommitOutcome {
    Committed,
    CommittedWithMaintenanceWarning { warning: String },
}

impl MetadataCommitOutcome {
    pub fn maintenance_warning(&self) -> Option<&str> {
        match self {
            Self::Committed => None,
            Self::CommittedWithMaintenanceWarning { warning } => Some(warning),
        }
    }
}

impl Session {
    pub fn set_planning_mode_persisted(
        &mut self,
        enabled: bool,
    ) -> anyhow::Result<MetadataCommitOutcome> {
        self.commit_metadata(|session| session.planning_mode = enabled)
    }

    pub fn set_saved_persisted(
        &mut self,
        saved: bool,
        label: Option<String>,
    ) -> anyhow::Result<MetadataCommitOutcome> {
        self.commit_metadata(|session| {
            if saved {
                session.mark_saved(label);
            } else {
                session.unmark_saved();
            }
        })
    }

    pub fn rename_title_persisted(
        &mut self,
        title: Option<String>,
        snapshot: Option<EnvSnapshot>,
    ) -> anyhow::Result<MetadataCommitOutcome> {
        self.commit_metadata(|session| {
            session.rename_title(title);
            if let Some(snapshot) = snapshot {
                session.record_env_snapshot(snapshot);
            }
        })
    }

    fn commit_metadata(
        &mut self,
        mutate: impl FnOnce(&mut Session),
    ) -> anyhow::Result<MetadataCommitOutcome> {
        if let Some(block) = self.migration_lease_block() {
            anyhow::bail!("Session metadata cannot be changed: {block}");
        }
        let previous_title = self.custom_title.clone();
        let previous_saved = self.saved;
        let previous_planning = self.planning_mode;
        let previous_label = self.save_label.clone();
        let previous_updated = self.updated_at;
        // Checkpointing may trim the small diagnostic vector before a failed write.
        let previous_env = self.env_snapshots.clone();
        let previous_persist = self.persist_state.clone();
        let previous_memory = self.memory_profile_cache.clone();
        let previous_dirty = self.memory_profile_dirty;
        mutate(self);
        match self.save() {
            Ok(()) => Ok(MetadataCommitOutcome::Committed),
            Err(error) => {
                // save_inner resets last_meta only after write_all of the journal
                // succeeds or the snapshot atomic rename succeeds. Optional
                // checkpoint failure after append must not undo that accepted write.
                let committed = self.persist_state.last_meta.as_ref().is_some_and(|meta| {
                    Some(meta) != previous_persist.last_meta.as_ref()
                        && meta.updated_at == self.updated_at
                        && meta.custom_title == self.custom_title
                        && meta.saved == self.saved
                        && meta.planning_mode == self.planning_mode
                        && meta.save_label == self.save_label
                });
                if committed {
                    return Ok(MetadataCommitOutcome::CommittedWithMaintenanceWarning {
                        warning: crate::util::format_error_chain(&error),
                    });
                }
                self.custom_title = previous_title;
                self.saved = previous_saved;
                self.planning_mode = previous_planning;
                self.save_label = previous_label;
                self.updated_at = previous_updated;
                self.env_snapshots = previous_env;
                self.persist_state = previous_persist;
                self.memory_profile_cache = previous_memory;
                self.memory_profile_dirty = previous_dirty;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
