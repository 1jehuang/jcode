//! Purpose: Shadow-publish the global native skills as one process-wide extension-runtime generation for observation only.
//! Invariants: Only the global registry enters, under Scope::User; trust covers exactly the directories load_global scans; nothing here changes skill loading or tool exposure.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/skill_generation.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/skill_generation_tests.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── crates/jcode-base/src/plugin.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/skill_generation.rs
//! ├── crates/jcode-app-core/src/agent/prompting.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! └── crates/jcode-app-core/src/tool/skill_generation_tests.rs

use super::Registry;
use crate::extension_ports::Scope;
use crate::extension_runtime::{NativeRefresh, Severity, StageContext, TrustCommit};
use crate::skill::SkillRegistry;
use std::sync::LazyLock;

static NATIVE: LazyLock<NativeRefresh> = LazyLock::new(|| {
    NativeRefresh::new(StageContext {
        tenant: "local".into(),
        scope: Scope::User,
        namespace: "native".into(),
    })
});

/// The directories `SkillRegistry::load_global` scans. Missing ones are skipped.
fn trusted_roots() -> TrustCommit {
    let mut roots = vec![crate::storage::user_home_path(".claude/plugins")];
    for rel in [".claude/skills", ".agents/skills"] {
        roots.push(crate::storage::user_home_path(rel));
    }
    roots.push(crate::storage::jcode_dir().map(|dir| dir.join("skills")));
    let mut trust = TrustCommit::default();
    let plugins = crate::plugin::enabled_user_plugins();
    for root in roots
        .into_iter()
        .flatten()
        .chain(plugins.into_iter().map(|p| p.root))
    {
        let _ = trust.commit(&root);
    }
    trust
}

/// Tool names this registry exposes; empty when the table is momentarily locked,
/// which only adds `unknown-tool` warnings.
pub(crate) fn host_tools(registry: &Registry) -> Vec<String> {
    registry
        .tools
        .try_read()
        .map(|tools| tools.keys().cloned().collect())
        .unwrap_or_default()
}

/// Refresh the shadow generation from the GLOBAL registry and report
/// `{revision, blocked}`. A failed refresh keeps the last good revision and
/// reports the failure's blockers, so withheld skills stay visible.
pub(crate) fn snapshot(global: &SkillRegistry, host_tools: &[String]) -> serde_json::Value {
    let (generation, diagnostics) = match NATIVE.refresh_from(global, &trusted_roots(), host_tools)
    {
        Ok(generation) => {
            let diagnostics = generation.diagnostics().to_vec();
            (generation, diagnostics)
        }
        Err(failure) => {
            crate::logging::warn(&format!(
                "skill generation refresh failed; keeping revision {}: {:?}",
                failure.retained_revision, failure.diagnostics
            ));
            (NATIVE.runtime().current(), failure.diagnostics)
        }
    };
    let blocked: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Blocking)
        .map(|d| serde_json::json!({"path": d.path, "code": d.code, "message": d.message}))
        .collect();
    serde_json::json!({"revision": generation.revision(), "blocked": blocked})
}

#[cfg(test)]
#[path = "skill_generation_tests.rs"]
mod tests;
