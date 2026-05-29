//! Infrastructure implementations — local/sidecar backends
//!
//! This module groups the "infra layer" concrete implementations of
//! `carpai-internal` traits. Each sub-module is a thin file that
//! implements one trait with a local or sidecar strategy.

pub mod bus;
pub mod exec;
pub mod fs;
pub mod mem;
pub mod store;

// Re-exports — users can `use carpai_core::infra::SessionStore` etc.
pub use bus::InProcessEventBus;
pub use exec::LocalToolExecutor;
pub use fs::LocalFileSystem;
pub use mem::LocalMemoryBackend;
pub use store::LocalFileSessionStore;
