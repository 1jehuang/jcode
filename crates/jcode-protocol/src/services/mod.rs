//! Purpose: Expose shared connection-service contract modules for clients and adapters.
//! Invariants: These types describe authority and availability only. They never resolve credentials, contact hosted services, or imply that an unavailable capability is supported.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/mod.rs
//! ├── crates/jcode-protocol/src/services/capability.rs
//! ├── crates/jcode-protocol/src/services/connection.rs
//! ├── crates/jcode-protocol/src/services/continuation.rs
//! ├── crates/jcode-protocol/src/services/desktop.rs
//! └── crates/jcode-protocol/src/services/tests.rs
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/services/mod.rs
//! └── crates/jcode-protocol/src/lib.rs

pub mod capability;
pub mod connection;
pub mod continuation;
pub mod desktop;

pub use capability::{AvailabilityReason, ServiceCapability, ServiceOperation};
pub use connection::{ConnectionLifecycle, ConnectionRef, OpaqueSecretRef};
pub use continuation::{ContinuationKind, ContinuationResult, ContinuationTicket, Omission};
pub use desktop::{DesktopAttachment, DesktopLaunchAck, DesktopLaunchRequest};

#[cfg(test)]
mod tests;
