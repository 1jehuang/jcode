//! Purpose: Bind captured Skill definitions and provenance to digest-identified inert invocation preparations.
//! Invariants: Preparation never reads source files or grants authority; all captured restrictions remain admission inputs and snapshots are fingerprints rather than publication sequences.
//! Outbound module/file tree:
//! crates/jcode-base/src/skill/preparation.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-base/src/skill/preparation_tests.rs
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/skill/preparation.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! └── crates/jcode-base/src/skill/preparation_tests.rs

use crate::extension_ports::{
    CapabilityDeclaration, ContributionDescriptor, ContributionIdentity, ExtensionSnapshot,
    InvocationPreparation, SCHEMA_VERSION, Scope, SourceKind,
};
use crate::skill::Skill;
use sha2::{Digest, Sha256};

/// Provenance is supplied by the discovery owner, never resolved by this adapter.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SkillPreparationContext {
    pub tenant: String,
    pub source_kind: SourceKind,
    pub scope: Scope,
    pub canonical_source: String,
    pub namespace: String,
    /// Already captured plugin root. None preserves an unresolved placeholder.
    pub plugin_root: Option<String>,
    /// Optional canonical relative provenance, not the host absolute Skill path.
    pub source_path: Option<String>,
    pub capabilities: Vec<CapabilityDeclaration>,
    pub model_request: Option<String>,
    pub fork_request: Option<String>,
    /// Captured requests only. No command parsing or execution occurs here.
    pub inline_actions: Vec<String>,
}

/// Captured tool ceilings and invocation eligibility remain explicit admission input.
/// A host advertising a capability still must enforce these restrictions separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRestrictions {
    pub allowed_tools: Option<Vec<String>>,
    pub disable_model_invocation: bool,
}

/// Immutable adapter over the actual parsed Skill, independent of its source lifetime.
#[derive(Debug, Clone)]
pub struct CapturedSkillPreparation {
    skill: Skill,
    context: SkillPreparationContext,
    descriptor: ContributionDescriptor,
    directory: String,
    restrictions: SkillRestrictions,
}

impl CapturedSkillPreparation {
    pub fn capture(
        skill: &Skill,
        mut context: SkillPreparationContext,
    ) -> Result<Self, &'static str> {
        let path = skill.path.to_str().ok_or("skill path is not UTF-8")?;
        let directory = skill
            .path
            .parent()
            .map(|path| path.to_str())
            .unwrap_or(Some("."))
            .ok_or("skill directory is not UTF-8")?
            .to_owned();
        if skill.allowed_tools.is_some() {
            require(&mut context.capabilities, "skill.allowed-tools");
        }
        if skill.disable_model_invocation {
            require(&mut context.capabilities, "skill.user-invocation-only");
        }
        if context.model_request.is_some() {
            require(&mut context.capabilities, "skill.model-request");
        }
        if context.fork_request.is_some() {
            require(&mut context.capabilities, "skill.fork-request");
        }
        if !context.inline_actions.is_empty() {
            require(&mut context.capabilities, "skill.inline-actions");
        }
        // A canonical tuple avoids delimiter ambiguity and binds even descriptive
        // metadata, restriction ordering, and the path used for substitution.
        let content_digest = digest(
            &serde_json::to_vec(&(
                "jcode.captured-skill.v1",
                SCHEMA_VERSION,
                &skill.name,
                &skill.description,
                &skill.content,
                path,
                &directory,
                &skill.allowed_tools,
                skill.disable_model_invocation,
                &context,
            ))
            .map_err(|_| "cannot encode captured skill")?,
        );
        let descriptor = ContributionDescriptor {
            identity: ContributionIdentity {
                tenant: context.tenant.clone(),
                source_kind: context.source_kind,
                scope: context.scope,
                canonical_source: context.canonical_source.clone(),
                namespace: context.namespace.clone(),
                local_name: skill.name.clone(),
                content_digest,
                schema_version: SCHEMA_VERSION,
            },
            display_name: skill.name.clone(),
            capabilities: context.capabilities.clone(),
        };
        descriptor.validate()?;
        let captured = Self {
            skill: skill.clone(),
            context,
            descriptor,
            directory,
            restrictions: SkillRestrictions {
                allowed_tools: skill.allowed_tools.clone(),
                disable_model_invocation: skill.disable_model_invocation,
            },
        };
        // Validate optional provenance and request bounds without touching source.
        captured.build("", 1).validate()?;
        Ok(captured)
    }

    pub fn descriptor(&self) -> &ContributionDescriptor {
        &self.descriptor
    }

    pub fn restrictions(&self) -> &SkillRestrictions {
        &self.restrictions
    }

    /// A deterministic single-contribution snapshot, not a publication sequence.
    /// Supported names describe host support only and never authorize an effect.
    pub fn snapshot(
        &self,
        mut supported_capabilities: Vec<String>,
    ) -> Result<ExtensionSnapshot, &'static str> {
        supported_capabilities.sort();
        supported_capabilities.dedup();
        let bytes = serde_json::to_vec(&(&self.descriptor, &supported_capabilities))
            .map_err(|_| "cannot encode skill snapshot")?;
        let hash = Sha256::digest(bytes);
        let revision = u64::from_be_bytes(hash[..8].try_into().expect("SHA256 prefix")).max(1);
        let snapshot = ExtensionSnapshot {
            revision,
            contributions: vec![self.descriptor.clone()],
            supported_capabilities,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Arguments are retained verbatim. Parsed arguments use Unicode whitespace,
    /// not shell quoting. Expansion follows Skill::invocation_text replacement order.
    pub fn prepare(
        &self,
        arguments: &str,
        snapshot: &ExtensionSnapshot,
    ) -> Result<InvocationPreparation, &'static str> {
        let preparation = self.build(arguments, snapshot.revision);
        self.validate_against(&preparation, snapshot)?;
        Ok(preparation)
    }

    /// Stronger than the generic port check: rejects stripped restrictions,
    /// changed requests/text, missing support, and changed descriptor metadata.
    pub fn validate_against(
        &self,
        preparation: &InvocationPreparation,
        snapshot: &ExtensionSnapshot,
    ) -> Result<(), &'static str> {
        preparation.validate_against(snapshot)?;
        if !snapshot
            .contributions
            .iter()
            .any(|descriptor| descriptor == &self.descriptor)
        {
            return Err("captured skill descriptor differs from snapshot");
        }
        for required in self
            .descriptor
            .capabilities
            .iter()
            .filter(|cap| cap.required)
        {
            if !preparation.required_capabilities.contains(&required.name) {
                return Err("invocation omits a required capability");
            }
            if !snapshot.supported_capabilities.contains(&required.name) {
                return Err("snapshot does not support a required capability");
            }
        }
        if preparation != &self.build(&preparation.original_arguments, snapshot.revision) {
            return Err("invocation differs from captured skill preparation");
        }
        Ok(())
    }

    fn build(&self, arguments: &str, revision: u64) -> InvocationPreparation {
        let body = self
            .skill
            .content
            .replace("${CLAUDE_SKILL_DIR}", &self.directory)
            .replace("$ARGUMENTS", arguments);
        let body = match &self.context.plugin_root {
            Some(root) => body.replace("${CLAUDE_PLUGIN_ROOT}", root),
            None => body,
        };
        InvocationPreparation {
            contribution: self.descriptor.identity.clone(),
            snapshot_revision: revision,
            original_arguments: arguments.to_owned(),
            parsed_arguments: arguments.split_whitespace().map(str::to_owned).collect(),
            expanded_prompt: format!(
                "Base directory for this skill: {}\n\n{body}",
                self.directory
            ),
            required_capabilities: self
                .descriptor
                .capabilities
                .iter()
                .filter(|cap| cap.required)
                .map(|cap| cap.name.clone())
                .collect(),
            model_request: self.context.model_request.clone(),
            fork_request: self.context.fork_request.clone(),
            inline_actions: self.context.inline_actions.clone(),
            source_path: self.context.source_path.clone(),
        }
    }
}

fn require(capabilities: &mut Vec<CapabilityDeclaration>, name: &str) {
    if let Some(capability) = capabilities.iter_mut().find(|cap| cap.name == name) {
        capability.required = true;
    } else {
        capabilities.push(CapabilityDeclaration {
            name: name.to_owned(),
            required: true,
            reason: "Captured skill requires separate admission and enforcement".to_owned(),
        });
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
#[path = "preparation_tests.rs"]
mod tests;
