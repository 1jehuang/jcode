//! Purpose: Expose the staged-contribution activation runtime, shared diagnostics and the explicit trust-commit gate.
//! Invariants: Staging never consults trust; only activation does, and trust commits are explicit canonical directories, never inferred from content.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/native.rs
//! ├── crates/jcode-base/src/extension_runtime/native_tests.rs
//! ├── crates/jcode-base/src/extension_runtime/publication.rs
//! ├── crates/jcode-base/src/extension_runtime/restriction.rs
//! ├── crates/jcode-base/src/extension_runtime/tests.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/native.rs
//! ├── crates/jcode-base/src/extension_runtime/native_tests.rs
//! ├── crates/jcode-base/src/extension_runtime/publication.rs
//! ├── crates/jcode-base/src/extension_runtime/tests.rs
//! └── crates/jcode-base/src/lib.rs

mod manifest;
mod native;
mod publication;
mod restriction;

pub use manifest::{Candidate, ContributionKind, ContributionSnapshot, StageContext};
pub use native::NativeRefresh;
pub use publication::{
    ExtensionRuntime, Generation, InvocationCaller, PreparedActivation, RefreshFailure,
};
pub use restriction::ToolCeiling;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Withholds the named source; on path "." it blocks the whole refresh.
    Blocking,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    /// Canonical relative source path of the staged file.
    pub path: String,
    pub field: Option<String>,
    pub message: String,
}

impl Diagnostic {
    pub(crate) fn new(
        severity: Severity,
        code: &'static str,
        path: impl Into<String>,
        field: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            code,
            path: path.into(),
            field: field.map(str::to_owned),
            message: message.into(),
        }
    }
}

/// Port for the trust owner (policy track). Staging never consults it; only
/// activation does, so untrusted content can be previewed but not published.
pub trait TrustedRoots {
    fn is_trusted(&self, canonical_root: &Path) -> bool;
}

/// Explicit in-memory trust commits over canonical directories. A commit covers
/// the directory and its descendants. Not persisted and not a policy decision.
#[derive(Debug, Clone, Default)]
pub struct TrustCommit {
    roots: BTreeSet<PathBuf>,
}

impl TrustCommit {
    pub fn commit(&mut self, root: &Path) -> std::io::Result<()> {
        self.roots.insert(root.canonicalize()?);
        Ok(())
    }
}

impl TrustedRoots for TrustCommit {
    fn is_trusted(&self, canonical_root: &Path) -> bool {
        self.roots
            .iter()
            .any(|root| canonical_root.starts_with(root))
    }
}

#[cfg(test)]
mod native_tests;
#[cfg(test)]
mod tests;
