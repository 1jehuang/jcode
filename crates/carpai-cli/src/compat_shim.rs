//! Compatibility shim for src/ modules not yet migrated
//!
//! This module provides re-exports from the root crate (src/lib.rs)
//! to maintain backward compatibility during migration.
//!
//! TODO: Remove this file once all dependencies are migrated to carpai-cli

// Re-export core modules that CLI depends on but are still in src/
#[cfg(not(feature = "standalone"))]
pub use crate::browser;
#[cfg(not(feature = "standalone"))]
pub use crate::gateway;
#[cfg(not(feature = "standalone"))]
pub use crate::memory;
#[cfg(not(feature = "standalone"))]
pub use crate::session;
#[cfg(not(feature = "standalone"))]
pub use crate::storage;
#[cfg(not(feature = "standalone"))]
pub use crate::tui as legacy_tui;

// When running in standalone mode (after full migration),
// these will be provided by actual implementations
#[cfg(feature = "standalone")]
compile_error!("Standalone mode not yet implemented - pending full migration");
