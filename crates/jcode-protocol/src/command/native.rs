//! Purpose: preserve native command metadata while domain execution contracts migrate.
//! Invariants: Native order, hidden flags, help and legacy routes remain exact; migration-pending entries have no typed handler.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! ├── crates/jcode-protocol/src/command/native/entries.rs
//! ├── crates/jcode-protocol/src/command/native/tests.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/native.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/native/entries.rs
//! ├── crates/jcode-protocol/src/command/native/tests.rs
//! ├── crates/jcode-tui/src/tui/app/completion_candidates.rs
//! └── crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs

use super::{CommandId, CompatibilityDisposition};
mod entries;
pub use entries::NATIVE_COMMANDS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeRouteClass {
    /// The old registry's public constructor, not a guarantee of local execution.
    LegacyPublic,
    /// The old remote constructor, not a daemon capability or authorization grant.
    LegacyRemote,
    LegacyHidden,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCommandDescriptor {
    pub name: &'static str,
    pub canonical: &'static str,
    pub help: &'static str,
    pub hidden: bool,
    pub route: NativeRouteClass,
}
impl NativeCommandDescriptor {
    pub const fn public(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            canonical: name,
            help,
            hidden: false,
            route: NativeRouteClass::LegacyPublic,
        }
    }
    pub const fn remote(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            canonical: name,
            help,
            hidden: false,
            route: NativeRouteClass::LegacyRemote,
        }
    }
    pub const fn hidden(name: &'static str, help: &'static str) -> Self {
        Self {
            name,
            canonical: name,
            help,
            hidden: true,
            route: NativeRouteClass::LegacyHidden,
        }
    }
    pub const fn alias(mut self, canonical: &'static str) -> Self {
        self.canonical = canonical;
        self
    }
    pub fn command_id(&self) -> CommandId {
        CommandId(format!(
            "jcode.native.{}",
            self.canonical.trim_start_matches('/')
        ))
    }
    pub fn compatibility(&self) -> CompatibilityDisposition {
        CompatibilityDisposition::MigrationPending
    }
    /// Native handlers own grammar/effect/busy/target semantics until explicit domain binding.
    pub const fn has_typed_handler(&self) -> bool {
        false
    }
}
pub fn native_command_entries() -> impl Iterator<Item = (&'static str, &'static str)> {
    NATIVE_COMMANDS
        .iter()
        .filter(|d| !d.hidden)
        .map(|d| (d.name, d.help))
}
pub fn native_command_names() -> impl Iterator<Item = &'static str> {
    NATIVE_COMMANDS.iter().map(|d| d.name)
}
/// Validates canonical references without importing aliases based on textual similarity.
pub fn validate_native_catalog() -> Result<(), &'static str> {
    let mut seen = std::collections::BTreeSet::new();
    for d in NATIVE_COMMANDS {
        if !seen.insert(d.name) {
            return Err("duplicate spelling");
        }
        let Some(canonical) = NATIVE_COMMANDS.iter().find(|c| c.name == d.canonical) else {
            return Err("missing canonical spelling");
        };
        if canonical.canonical != canonical.name {
            return Err("alias chain");
        }
        if d.help.is_empty() {
            return Err("missing help");
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
const EFFORT_HELP: &str = "Show/change reasoning effort (⌥+left/right)";
#[cfg(not(target_os = "macos"))]
const EFFORT_HELP: &str = "Show/change reasoning effort (Alt+left/right)";

#[cfg(test)]
mod tests;
