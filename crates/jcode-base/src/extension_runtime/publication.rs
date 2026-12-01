//! Purpose: Publish whole contribution generations by atomic swap and prepare inert invocations with attenuated tool exposure.
//! Invariants: Readers see one whole generation; a failed or conflicting refresh retains the last good generation with diagnostics; exposed tools are a subset of the caller-supplied set.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/publication.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/restriction.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_runtime/publication.rs
//! └── crates/jcode-base/src/extension_runtime/mod.rs

use super::manifest::{Candidate, ContributionKind, ContributionSnapshot, ENFORCED_CAPABILITIES};
use super::restriction::ToolCeiling;
use super::{Diagnostic, Severity, TrustedRoots};
use crate::extension_ports::{ExtensionSnapshot, InvocationPreparation};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationCaller {
    User,
    Model,
}

/// One published, immutable contribution set. Readers hold it through an `Arc`,
/// so they observe either all of it or none of it.
#[derive(Debug)]
pub struct Generation {
    contributions: Vec<ContributionSnapshot>,
    diagnostics: Vec<Diagnostic>,
    snapshot: ExtensionSnapshot,
}

/// Inert preparation plus the attenuated tool set the invocation may see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedActivation {
    pub preparation: InvocationPreparation,
    pub ceiling: ToolCeiling,
    pub exposed_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshFailure {
    /// The generation that stays published.
    pub retained_revision: u64,
    pub diagnostics: Vec<Diagnostic>,
}

impl Generation {
    /// Zero means nothing has been published yet.
    pub fn revision(&self) -> u64 {
        self.snapshot.revision
    }
    pub fn contributions(&self) -> &[ContributionSnapshot] {
        &self.contributions
    }
    /// Non-blocking diagnostics retained with this generation.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
    pub fn snapshot(&self) -> &ExtensionSnapshot {
        &self.snapshot
    }

    /// `available_tools` is what the caller already exposes after session policy;
    /// the result can only be a subset of it.
    pub fn prepare(
        &self,
        kind: ContributionKind,
        name: &str,
        arguments: &str,
        caller: InvocationCaller,
        available_tools: &[String],
    ) -> Result<PreparedActivation, &'static str> {
        let contribution = self
            .contributions
            .iter()
            .find(|c| c.kind() == kind && c.name() == name)
            .ok_or("contribution is not active in this generation")?;
        if contribution.user_invocation_only() && caller == InvocationCaller::Model {
            return Err("contribution is user-invocation-only");
        }
        let descriptor = contribution.descriptor();
        let source = &descriptor.identity.canonical_source;
        let directory = contribution
            .canonical_root()
            .join(Path::new(source).parent().unwrap_or(Path::new("")));
        let preparation = InvocationPreparation {
            contribution: descriptor.identity.clone(),
            snapshot_revision: self.revision(),
            original_arguments: arguments.to_owned(),
            parsed_arguments: arguments.split_whitespace().map(str::to_owned).collect(),
            expanded_prompt: contribution
                .body()
                .replace("${CLAUDE_SKILL_DIR}", &directory.display().to_string())
                .replace("$ARGUMENTS", arguments),
            required_capabilities: descriptor
                .capabilities
                .iter()
                .filter(|cap| cap.required)
                .map(|cap| cap.name.clone())
                .collect(),
            model_request: None,
            fork_request: None,
            inline_actions: Vec::new(),
            source_path: Some(source.clone()),
        };
        preparation.validate_against(&self.snapshot)?;
        Ok(PreparedActivation {
            preparation,
            ceiling: contribution.ceiling().clone(),
            exposed_tools: contribution.ceiling().expose(available_tools),
        })
    }
}

/// Generation-swap publisher. A refresh either replaces the whole set or leaves
/// the last good generation untouched and records why.
#[derive(Debug)]
pub struct ExtensionRuntime {
    current: RwLock<Arc<Generation>>,
    last_failure: Mutex<Option<RefreshFailure>>,
}

impl Default for ExtensionRuntime {
    fn default() -> Self {
        let empty = Generation {
            contributions: Vec::new(),
            diagnostics: Vec::new(),
            snapshot: ExtensionSnapshot {
                revision: 0,
                contributions: Vec::new(),
                supported_capabilities: Vec::new(),
            },
        };
        Self {
            current: RwLock::new(Arc::new(empty)),
            last_failure: Mutex::new(None),
        }
    }
}

impl ExtensionRuntime {
    pub fn current(&self) -> Arc<Generation> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn last_failure(&self) -> Option<RefreshFailure> {
        self.last_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Trust-gated, all-or-nothing publication. `expected_revision` makes
    /// concurrent refreshes conflict instead of overwriting each other.
    pub fn refresh(
        &self,
        expected_revision: u64,
        candidate: &Candidate,
        trust: &dyn TrustedRoots,
        host_tools: &[String],
    ) -> Result<Arc<Generation>, RefreshFailure> {
        let mut diagnostics = candidate.diagnostics().to_vec();
        for contribution in candidate.contributions() {
            let path = contribution.descriptor().identity.canonical_source.as_str();
            if !trust.is_trusted(contribution.canonical_root()) {
                let message = "source directory has no trust commit; staged but not activated";
                diagnostics.push(Diagnostic::new(
                    Severity::Blocking,
                    "untrusted-root",
                    path,
                    None,
                    message,
                ));
            }
            let ceiling = contribution.ceiling();
            for tool in ceiling
                .allowed()
                .into_iter()
                .flatten()
                .chain(ceiling.denied())
            {
                if !host_tools.contains(tool) {
                    let message = format!("{tool:?} is not a host tool; it can never be exposed");
                    diagnostics.push(Diagnostic::new(
                        Severity::Warning,
                        "unknown-tool",
                        path,
                        None,
                        message,
                    ));
                }
            }
        }
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        if current.revision() != expected_revision {
            let message = format!(
                "expected revision {expected_revision}, found {}",
                current.revision()
            );
            diagnostics.push(Diagnostic::new(
                Severity::Blocking,
                "revision-conflict",
                ".",
                None,
                message,
            ));
        }
        let snapshot = ExtensionSnapshot {
            revision: current.revision() + 1,
            contributions: candidate
                .contributions()
                .iter()
                .map(|c| c.descriptor().clone())
                .collect(),
            supported_capabilities: ENFORCED_CAPABILITIES.map(str::to_owned).to_vec(),
        };
        if let Err(message) = snapshot.validate() {
            diagnostics.push(Diagnostic::new(
                Severity::Blocking,
                "snapshot-invalid",
                ".",
                None,
                message,
            ));
        }
        if diagnostics.iter().any(|d| d.severity == Severity::Blocking) {
            let failure = RefreshFailure {
                retained_revision: current.revision(),
                diagnostics,
            };
            *self
                .last_failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(failure.clone());
            return Err(failure);
        }
        let generation = Arc::new(Generation {
            contributions: candidate.contributions().to_vec(),
            diagnostics,
            snapshot,
        });
        *current = generation.clone();
        *self
            .last_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        Ok(generation)
    }
}
