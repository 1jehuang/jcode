//! Purpose: Provide immutable session port revisions and conditional mutation receipts.
//! Invariants: A revision never changes after publication; stale writes preserve the live revision and expose a conflict.
//! Outbound tree: crates/jcode-base/src/session/ports.rs
//! └── none
//! Inbound consuming file tree: crates/jcode-base/src/session/ports.rs
//! └── crates/jcode-base/src/session.rs

use serde::{Deserialize, Serialize};

/// The durable state observed by a session port consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPortRevision {
    pub revision: u64,
    pub outbound: Vec<String>,
    pub inbound: Vec<String>,
}

impl SessionPortRevision {
    pub fn new(revision: u64, outbound: Vec<String>, inbound: Vec<String>) -> Self {
        Self {
            revision,
            outbound,
            inbound,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPortReceipt {
    Applied { revision: u64 },
    Conflict { expected: u64, actual: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPort {
    current: SessionPortRevision,
}

impl SessionPort {
    pub fn new(outbound: Vec<String>, inbound: Vec<String>) -> Self {
        Self {
            current: SessionPortRevision::new(0, outbound, inbound),
        }
    }

    /// Returns a detached snapshot. Callers cannot mutate the published revision.
    pub fn revision(&self) -> SessionPortRevision {
        self.current.clone()
    }

    /// Applies a change only when the caller still owns the observed revision.
    pub fn replace(
        &mut self,
        expected_revision: u64,
        outbound: Vec<String>,
        inbound: Vec<String>,
    ) -> SessionPortReceipt {
        if expected_revision != self.current.revision {
            return SessionPortReceipt::Conflict {
                expected: expected_revision,
                actual: self.current.revision,
            };
        }
        let revision = self
            .current
            .revision
            .checked_add(1)
            .expect("session port revision exhausted");
        self.current = SessionPortRevision::new(revision, outbound, inbound);
        SessionPortReceipt::Applied { revision }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_immutable_and_keep_both_trees() {
        let mut port = SessionPort::new(vec!["out/a".into()], vec!["in/root".into()]);
        let snapshot = port.revision();
        let receipt = port.replace(0, vec!["out/b".into()], vec!["in/child".into()]);
        assert_eq!(receipt, SessionPortReceipt::Applied { revision: 1 });
        assert_eq!(snapshot.revision, 0);
        assert_eq!(snapshot.outbound, vec!["out/a"]);
        assert_eq!(snapshot.inbound, vec!["in/root"]);
        assert_eq!(port.revision().outbound, vec!["out/b"]);
    }

    #[test]
    fn stale_revision_returns_conflict_without_overwrite() {
        let mut port = SessionPort::new(vec![], vec![]);
        assert_eq!(
            port.replace(0, vec!["first".into()], vec![]),
            SessionPortReceipt::Applied { revision: 1 }
        );
        assert_eq!(
            port.replace(0, vec!["stale".into()], vec![]),
            SessionPortReceipt::Conflict {
                expected: 0,
                actual: 1
            }
        );
        assert_eq!(port.revision().outbound, vec!["first"]);
    }
    #[test]
    fn revision_exhaustion_does_not_reuse_a_revision() {
        let mut port = SessionPort {
            current: SessionPortRevision::new(u64::MAX, vec![], vec![]),
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            port.replace(u64::MAX, vec!["unreachable".into()], vec![])
        }));
        assert!(result.is_err());
    }
}
