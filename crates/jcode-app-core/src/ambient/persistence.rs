//! Purpose: Persist ambient state and atomically transact the scheduled delivery journal.
//! Invariants: Reload under stable queue lock before mutation and publish memory only after durable write.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/persistence.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/delivery_types.rs
//! ├── crates/jcode-app-core/src/ambient/paths.rs
//! ├── crates/jcode-app-core/src/ambient/queue_transaction_tests.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/platform.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/persistence.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/delivery.rs
//! ├── crates/jcode-app-core/src/ambient/delivery_tests.rs
//! ├── crates/jcode-app-core/src/ambient/manager.rs
//! └── crates/jcode-app-core/src/ambient/queue_transaction_tests.rs
use anyhow::Result;
use chrono::Utc;
use std::path::PathBuf;

use super::delivery_types::{DeliveryRecord, DeliveryState};
use super::paths::{lock_path, state_path};
use super::{AmbientCycleResult, AmbientState, AmbientStatus, CycleStatus, ScheduledItem};
use crate::storage;

#[cfg(test)]
#[path = "queue_transaction_tests.rs"]
mod queue_transaction_tests;

// ---------------------------------------------------------------------------
// AmbientState persistence
// ---------------------------------------------------------------------------

impl AmbientState {
    pub fn load() -> Result<Self> {
        let path = state_path()?;
        if path.exists() {
            storage::read_json(&path)
        } else {
            Ok(Self::default())
        }
    }

    pub fn save(&self) -> Result<()> {
        storage::write_json(&state_path()?, self)
    }

    pub fn record_cycle(&mut self, result: &AmbientCycleResult) {
        self.last_run = Some(result.ended_at);
        self.last_summary = Some(result.summary.clone());
        self.last_compactions = Some(result.compactions);
        self.last_memories_modified = Some(result.memories_modified);
        self.total_cycles += 1;

        match result.status {
            CycleStatus::Complete => {
                if let Some(ref req) = result.next_schedule {
                    let next = req.wake_at.unwrap_or_else(|| {
                        Utc::now()
                            + chrono::Duration::minutes(req.wake_in_minutes.unwrap_or(30) as i64)
                    });
                    self.status = AmbientStatus::Scheduled { next_wake: next };
                } else {
                    self.status = AmbientStatus::Idle;
                }
            }
            CycleStatus::Interrupted | CycleStatus::Incomplete => {
                self.status = AmbientStatus::Idle;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ScheduledQueue
// ---------------------------------------------------------------------------

/// Read the queue entry by entry. Timed todo reviews (`todo_review` targets)
/// were removed with item-level blockers, and one unreadable legacy entry must
/// not cost the user every other scheduled task. A file that is not a JSON
/// list is still an error, so corruption never reads as an empty queue.
fn read_records(path: &std::path::Path) -> Result<Vec<DeliveryRecord>> {
    let entries: Vec<serde_json::Value> = storage::read_json(path)?;
    entries
        .into_iter()
        .filter_map(|entry| match serde_json::from_value(entry.clone()) {
            Ok(item) => Some(Ok(item)),
            Err(error) => {
                if serde_json::from_value::<ScheduledItem>(entry).is_ok() {
                    return Some(Err(error.into()));
                }
                crate::logging::warn(&format!(
                    "Dropping unreadable scheduled item from {}: {error}",
                    path.display()
                ));
                None
            }
        })
        .collect()
}

pub struct ScheduledQueue {
    pub(super) items: Vec<ScheduledItem>,
    pub(super) path: PathBuf,
}

impl ScheduledQueue {
    pub fn load(path: PathBuf) -> Self {
        let mut queue = Self {
            items: Vec::new(),
            path,
        };
        if let Err(error) = queue.transact_records(|_| Ok(())) {
            crate::logging::warn(&format!("Failed to load scheduled queue: {error:#}"));
        }
        queue
    }

    /// Lock a separate stable inode: atomic JSON replacement must not replace
    /// the inode carrying the lock. Reload under lock, and publish only after
    /// the entire mutation was durably saved. Never write a cached snapshot.
    pub(super) fn transact<T>(
        &mut self,
        update: impl FnOnce(&mut Vec<ScheduledItem>) -> Result<T>,
    ) -> Result<T> {
        self.transact_records(|records| {
            let mut items: Vec<_> = records
                .iter()
                .filter(|r| r.delivery.active())
                .map(|r| r.item.clone())
                .collect();
            let result = update(&mut items)?;
            for record in records.iter_mut().filter(|r| r.delivery.active()) {
                if !items.iter().any(|i| i.id == record.item.id) {
                    anyhow::ensure!(
                        matches!(record.delivery, DeliveryState::Pending),
                        "Cannot destructively dequeue an owned delivery"
                    );
                    record.delivery = DeliveryState::Delivered { at: Utc::now() };
                }
            }
            for item in items {
                if let Some(record) = records.iter_mut().find(|r| r.item.id == item.id) {
                    record.item = item;
                } else {
                    records.push(DeliveryRecord {
                        item,
                        delivery: DeliveryState::Pending,
                    });
                }
            }
            Ok(result)
        })
    }

    pub(super) fn transact_records<T>(
        &mut self,
        update: impl FnOnce(&mut Vec<DeliveryRecord>) -> Result<T>,
    ) -> Result<T> {
        if let Some(parent) = self.path.parent() {
            storage::ensure_dir(parent)?;
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("json.lock"))?;
        // A concurrent process spawn briefly duplicates this process's open file
        // descriptions, keeping a just-released flock alive; retry for a moment.
        let mut attempts = 0;
        while let Err(error) = lock.try_lock() {
            attempts += 1;
            if attempts >= 20 || !matches!(error, std::fs::TryLockError::WouldBlock) {
                anyhow::bail!("Scheduled queue is busy: {error}");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut latest = if self.path.exists() {
            read_records(&self.path)?
        } else {
            Vec::new()
        };
        let before = latest.clone();
        let result = update(&mut latest)?;
        if latest != before {
            storage::write_json(&self.path, &latest)?;
        }
        self.items = latest
            .into_iter()
            .filter(|r| r.delivery.active())
            .map(|r| r.item)
            .collect();
        Ok(result)
    }

    pub fn try_push(&mut self, item: ScheduledItem) -> Result<()> {
        self.transact(|items| {
            items.push(item);
            Ok(())
        })
    }

    pub fn push(&mut self, item: ScheduledItem) {
        if let Err(error) = self.try_push(item) {
            crate::logging::warn(&format!("Failed to persist scheduled item: {error:#}"));
        }
    }

    fn take_ready(&mut self, direct_only: bool) -> Result<Vec<ScheduledItem>> {
        self.transact(|items| {
            let now = Utc::now();
            let (mut ready, remaining): (Vec<_>, Vec<_>) =
                std::mem::take(items).into_iter().partition(|item| {
                    item.scheduled_for <= now && (!direct_only || item.target.is_direct_delivery())
                });
            *items = remaining;
            ready.sort_by(|a, b| {
                b.priority
                    .cmp(&a.priority)
                    .then_with(|| a.scheduled_for.cmp(&b.scheduled_for))
            });
            Ok(ready)
        })
    }

    pub fn pop_ready(&mut self) -> Vec<ScheduledItem> {
        self.take_ready(false).unwrap_or_else(|error| {
            crate::logging::warn(&format!("Failed to claim scheduled items: {error:#}"));
            Vec::new()
        })
    }

    pub fn take_ready_direct_items(&mut self) -> Vec<ScheduledItem> {
        self.take_ready(true).unwrap_or_else(|error| {
            crate::logging::warn(&format!(
                "Failed to claim direct scheduled items: {error:#}"
            ));
            Vec::new()
        })
    }

    pub fn peek_next(&self) -> Option<&ScheduledItem> {
        self.items.iter().min_by_key(|i| i.scheduled_for)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[ScheduledItem] {
        &self.items
    }
}

// ---------------------------------------------------------------------------
// AmbientLock  (single-instance guard)
// ---------------------------------------------------------------------------

pub struct AmbientLock {
    pub(crate) lock_path: PathBuf,
}

impl AmbientLock {
    /// Try to acquire the ambient lock.
    /// Returns `Ok(Some(lock))` if acquired, `Ok(None)` if another instance
    /// already holds it, or `Err` on I/O failure.
    pub fn try_acquire() -> Result<Option<Self>> {
        let path = lock_path()?;

        // Check existing lock
        if path.exists() {
            if let Ok(contents) = std::fs::read_to_string(&path)
                && let Ok(pid) = contents.trim().parse::<u32>()
                && is_pid_alive(pid)
            {
                return Ok(None); // Another instance is running
            }
            let _ = std::fs::remove_file(&path);
        }

        // Write our PID
        let pid = std::process::id();
        if let Some(parent) = path.parent() {
            storage::ensure_dir(parent)?;
        }
        std::fs::write(&path, pid.to_string())?;

        Ok(Some(Self { lock_path: path }))
    }

    pub fn release(self) -> Result<()> {
        let _ = std::fs::remove_file(&self.lock_path);
        // Drop runs, but we already cleaned up
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for AmbientLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

fn is_pid_alive(pid: u32) -> bool {
    crate::platform::is_process_running(pid)
}
