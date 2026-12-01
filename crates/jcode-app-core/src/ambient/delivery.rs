//! Purpose: Own scheduled delivery claims and fenced journal transitions.
//! Invariants: OS ownership excludes concurrent execution, conditional tokens fence receipts, uncertain effects never auto replay.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/ambient/delivery.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient/delivery_tests.rs
//! ├── crates/jcode-app-core/src/ambient/delivery_types.rs
//! ├── crates/jcode-app-core/src/ambient/persistence.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: rand [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/ambient/delivery.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! └── crates/jcode-app-core/src/ambient/delivery_tests.rs
use super::ScheduledItem;
use super::delivery_types::DeliveryState;
use super::persistence::ScheduledQueue;
use crate::storage;
use anyhow::Result;
use chrono::Utc;

#[cfg(test)]
use super::{AmbientManager, Priority, ScheduleRequest, ScheduleTarget};

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;

/// Non-cloneable execution ownership. Dropping leaves the persisted claim for
/// recovery. A replacement owner writes a new token before attempting delivery.
pub struct DeliveryClaim {
    pub item: ScheduledItem,
    token: String,
    _owner: std::fs::File,
}

impl ScheduledQueue {
    pub fn remove_by_id(&mut self, id: &str) -> Result<Option<ScheduledItem>> {
        self.cancel_owned(id, None)
    }

    fn owner_lock(&self, id: &str) -> Result<Option<std::fs::File>> {
        let directory = self.path.with_extension("claims");
        storage::ensure_dir(&directory)?;
        // Encode the complete ID, including legacy IDs, without path traversal.
        let name: String = id.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Claim one due item in priority/time/insertion order. Keep the ownership
    /// lock through delivery and acknowledgement, including across await points.
    pub fn claim_direct(&mut self) -> Result<Option<DeliveryClaim>> {
        let path = self.path.clone();
        self.transact_records(|records| {
            let now = Utc::now();
            for record in records.iter_mut() {
                if matches!(record.delivery, DeliveryState::Delivering { .. }) {
                    let probe = ScheduledQueue { items: vec![], path: path.clone() };
                    if probe.owner_lock(&record.item.id)?.is_some() {
                        record.delivery = DeliveryState::Uncertain { error: "Delivery owner exited after effect admission. Reconcile target before retry.".into() };
                    }
                }
            }
            let mut candidates: Vec<_> = records.iter_mut().filter(|r| {
                r.delivery.active() && r.item.target.is_direct_delivery()
                    && !matches!(r.delivery, DeliveryState::Delivering { .. } | DeliveryState::Uncertain { .. })
                    && r.item.scheduled_for <= now
                    && !matches!(&r.delivery, DeliveryState::Retry { retry_at, .. } if *retry_at > now)
            }).collect();
            candidates.sort_by(|a, b| b.item.priority.cmp(&a.item.priority)
                .then_with(|| a.item.scheduled_for.cmp(&b.item.scheduled_for)));
            for record in candidates {
                let probe = ScheduledQueue { items: vec![], path: path.clone() };
                if let Some(owner) = probe.owner_lock(&record.item.id)? {
                    let token = format!("{:032x}", rand::random::<u128>());
                    record.delivery = DeliveryState::Claimed { token: token.clone() };
                    return Ok(Some(DeliveryClaim { item: record.item.clone(), token, _owner: owner }));
                }
            }
            Ok(None)
        })
    }

    /// False means cancellation or a newer claim fenced this delivery out.
    pub fn claim_current(&mut self, claim: &DeliveryClaim) -> Result<bool> {
        self.transact_records(|records| Ok(records.iter().any(|r| {
            r.item.id == claim.item.id
                && matches!(&r.delivery, DeliveryState::Claimed { token } | DeliveryState::Delivering { token } if token == &claim.token)
        })))
    }

    pub fn begin_delivery(&mut self, claim: &DeliveryClaim) -> Result<bool> {
        self.transact_records(|records| {
            let Some(record) = records.iter_mut().find(|r| r.item.id == claim.item.id
                && matches!(&r.delivery, DeliveryState::Claimed { token } if token == &claim.token)) else { return Ok(false); };
            record.delivery = DeliveryState::Delivering { token: claim.token.clone() };
            Ok(true)
        })
    }

    pub fn finish_delivery(
        &mut self,
        claim: &DeliveryClaim,
        error: Option<String>,
    ) -> Result<bool> {
        self.transact_records(|records| {
            let Some(record) = records.iter_mut().find(|r| r.item.id == claim.item.id
                && matches!(&r.delivery, DeliveryState::Claimed { token } | DeliveryState::Delivering { token } if token == &claim.token)) else {
                return Ok(false);
            };
            record.delivery = match error {
                Some(error) if matches!(record.delivery, DeliveryState::Delivering { .. }) => DeliveryState::Uncertain { error },
                Some(error) => DeliveryState::Retry { error, retry_at: Utc::now() + chrono::Duration::seconds(30) },
                None => DeliveryState::Delivered { at: Utc::now() },
            };
            Ok(true)
        })
    }

    pub fn delivery_states(&mut self) -> Result<Vec<(ScheduledItem, DeliveryState)>> {
        self.transact_records(|records| {
            Ok(records
                .iter()
                .map(|r| (r.item.clone(), r.delivery.clone()))
                .collect())
        })
    }

    pub fn cancel_owned(&mut self, id: &str, owner: Option<&str>) -> Result<Option<ScheduledItem>> {
        self.transact_records(|records| {
            let Some(record) = records
                .iter_mut()
                .find(|r| r.item.id == id && r.delivery.active())
            else {
                return Ok(None);
            };
            if let Some(owner) = owner {
                anyhow::ensure!(
                    record.item.created_by_session == owner,
                    "Scheduled task belongs to another session"
                );
            }
            record.delivery = DeliveryState::Cancelled { at: Utc::now() };
            Ok(Some(record.item.clone()))
        })
    }
}
