//! Purpose: Refresh native SkillRegistry skills into published generations for a future app-core caller.
//! Invariants: A failed refresh keeps the last good generation; the revision moves only when the contribution digest set changes.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/native.rs
//! ├── crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/publication.rs
//! ├── crates/jcode-base/src/skill.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_runtime/native.rs
//! └── crates/jcode-base/src/extension_runtime/mod.rs
use super::TrustedRoots;
use super::manifest::{Candidate, StageContext};
use super::publication::{ExtensionRuntime, Generation, RefreshFailure};
use crate::skill::SkillRegistry;
use std::sync::Arc;

/// Native skill refresh for a future app-core caller: stages the loaded
/// registry, publishes every unblocked skill, and keeps the last good generation
/// when the refresh fails. Revisions move only when the digest set changes.
#[derive(Debug)]
pub struct NativeRefresh {
    runtime: ExtensionRuntime,
    context: StageContext,
}

impl NativeRefresh {
    pub fn new(context: StageContext) -> Self {
        Self {
            runtime: ExtensionRuntime::default(),
            context,
        }
    }

    pub fn runtime(&self) -> &ExtensionRuntime {
        &self.runtime
    }

    /// Refresh from the process-wide `SkillRegistry::shared_snapshot()`.
    pub fn refresh(
        &self,
        trust: &dyn TrustedRoots,
        host_tools: &[String],
    ) -> Result<Arc<Generation>, RefreshFailure> {
        self.refresh_from(&SkillRegistry::shared_snapshot(), trust, host_tools)
    }

    /// Refresh from an explicit registry, such as a working-directory overlay.
    pub fn refresh_from(
        &self,
        registry: &SkillRegistry,
        trust: &dyn TrustedRoots,
        host_tools: &[String],
    ) -> Result<Arc<Generation>, RefreshFailure> {
        let mut candidate = Candidate::default();
        candidate.add_registry(registry, &self.context);
        let expected = self.runtime.current().revision();
        self.runtime
            .refresh(expected, &candidate, trust, host_tools)
    }
}
