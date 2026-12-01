//! Purpose: Expose explicit local artifact storage and migration APIs.
//! Invariants: Local storage never claims hosted publication or account authority.
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/blobs.rs
//! ├── crates/jcode-base/src/artifacts/migration.rs
//! ├── crates/jcode-base/src/artifacts/migration_tests.rs
//! ├── crates/jcode-base/src/artifacts/ports.rs
//! ├── crates/jcode-base/src/artifacts/recovery.rs
//! ├── crates/jcode-base/src/artifacts/repository.rs
//! ├── crates/jcode-base/src/artifacts/schema.rs
//! ├── crates/jcode-base/src/artifacts/tests.rs
//! ├── crates/jcode-base/src/artifacts/transfer.rs
//! └── crates/jcode-base/src/artifacts/transfer_tests.rs
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/mod.rs
//! ├── crates/jcode-base/src/artifacts/migration.rs
//! ├── crates/jcode-base/src/artifacts/migration_tests.rs
//! ├── crates/jcode-base/src/artifacts/recovery.rs
//! ├── crates/jcode-base/src/artifacts/tests.rs
//! ├── crates/jcode-base/src/artifacts/transfer.rs
//! ├── crates/jcode-base/src/artifacts/transfer_tests.rs
//! └── crates/jcode-base/src/lib.rs
mod blobs;
pub mod migration;
mod recovery;
mod repository;
pub use recovery::RecoveryReceipt;
pub mod ports;
pub mod schema;
pub mod transfer;

pub use repository::{LocalPrincipal, Repository};
pub use schema::*;

#[cfg(test)]
mod migration_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;
