//! Purpose: inert extension contribution identity, capability declarations, and invocation preparation ports.
//! Invariants: validation is structural and side-effect free. These values do not discover
//! files, authenticate sources, grant capabilities, execute commands, contact a remote host,
//! or authorize model, fork, filesystem, network, or process effects. Consumers must perform
//! admission and authorization separately.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_ports.rs
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_ports.rs
//! └── crates/jcode-base/src/lib.rs

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Local,
    Imported,
    McpPrompt,
    McpSkill,
    Plugin,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    User,
    Project,
    Session,
}

/// Stable identity for one contribution. The digest identifies content, not trust.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContributionIdentity {
    pub tenant: String,
    pub source_kind: SourceKind,
    pub scope: Scope,
    pub canonical_source: String,
    pub namespace: String,
    pub local_name: String,
    pub content_digest: String,
    pub schema_version: u32,
}

impl ContributionIdentity {
    pub fn validate(&self) -> Result<(), &'static str> {
        for value in [
            &self.tenant,
            &self.canonical_source,
            &self.namespace,
            &self.local_name,
        ] {
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
                return Err("contribution identity field is invalid");
            }
        }
        if self.schema_version != SCHEMA_VERSION {
            return Err("unsupported contribution schema");
        }
        if !is_sha256(&self.content_digest) {
            return Err("content digest must be sha256 hex");
        }
        if self.namespace.contains('/')
            || self.namespace.contains('\\')
            || self.local_name.contains('/')
            || self.local_name.contains('\\')
        {
            return Err("contribution names must not contain path separators");
        }
        Ok(())
    }
}

/// A declared need, never a capability grant. `required` describes admission input.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CapabilityDeclaration {
    pub name: String,
    pub required: bool,
    pub reason: String,
}

impl CapabilityDeclaration {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.name.is_empty()
            || self.name.len() > 128
            || self.name.chars().any(char::is_control)
            || self.reason.len() > 512
            || self.reason.chars().any(char::is_control)
        {
            return Err("invalid capability declaration");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContributionDescriptor {
    pub identity: ContributionIdentity,
    pub display_name: String,
    pub capabilities: Vec<CapabilityDeclaration>,
}

impl ContributionDescriptor {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.identity.validate()?;
        if self.display_name.is_empty()
            || self.display_name.len() > 256
            || self.display_name.chars().any(char::is_control)
        {
            return Err("invalid contribution display name");
        }
        if self.capabilities.iter().any(|cap| cap.validate().is_err()) {
            return Err("invalid contribution capability declaration");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExtensionSnapshot {
    pub revision: u64,
    pub contributions: Vec<ContributionDescriptor>,
    pub supported_capabilities: Vec<String>,
}

impl ExtensionSnapshot {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.revision == 0 {
            return Err("snapshot revision must be non-zero");
        }
        for contribution in &self.contributions {
            contribution.validate()?;
        }
        if self
            .contributions
            .iter()
            .enumerate()
            .any(|(index, contribution)| {
                self.contributions[index + 1..]
                    .iter()
                    .any(|other| other.identity == contribution.identity)
            })
        {
            return Err("snapshot contains duplicate contribution identities");
        }
        if self
            .supported_capabilities
            .iter()
            .any(|cap| cap.is_empty() || cap.len() > 128 || cap.chars().any(char::is_control))
        {
            return Err("invalid supported capability");
        }
        Ok(())
    }
}

/// Parsed arguments and prompt content remain inert until a separately authorized adapter acts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct InvocationPreparation {
    pub contribution: ContributionIdentity,
    pub snapshot_revision: u64,
    pub original_arguments: String,
    pub parsed_arguments: Vec<String>,
    pub expanded_prompt: String,
    pub required_capabilities: Vec<String>,
    pub model_request: Option<String>,
    pub fork_request: Option<String>,
    pub inline_actions: Vec<String>,
    pub source_path: Option<String>,
}

impl InvocationPreparation {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.contribution.validate()?;
        if self.snapshot_revision == 0 {
            return Err("invocation snapshot revision must be non-zero");
        }
        for value in [&self.original_arguments, &self.expanded_prompt] {
            if value.len() > 1_048_576 || has_non_text_control(value) {
                return Err("invocation text is invalid");
            }
        }
        for values in [
            &self.parsed_arguments,
            &self.required_capabilities,
            &self.inline_actions,
        ] {
            if values
                .iter()
                .any(|value| value.len() > 16_384 || has_non_text_control(value))
            {
                return Err("invocation field is invalid");
            }
        }
        for value in [&self.model_request, &self.fork_request] {
            if value
                .as_ref()
                .is_some_and(|value| value.len() > 16_384 || has_non_text_control(value))
            {
                return Err("invocation request is invalid");
            }
        }
        if let Some(path) = &self.source_path {
            validate_relative_path(path)?;
        }
        Ok(())
    }

    /// Checks that the preparation is bound to a descriptor in the captured snapshot.
    /// This is snapshot consistency only, not admission or authorization.
    pub fn validate_against(&self, snapshot: &ExtensionSnapshot) -> Result<(), &'static str> {
        self.validate()?;
        snapshot.validate()?;
        if self.snapshot_revision != snapshot.revision {
            return Err("invocation references a different snapshot revision");
        }
        let descriptor = snapshot
            .contributions
            .iter()
            .find(|descriptor| descriptor.identity == self.contribution)
            .ok_or("invocation contribution is absent from snapshot")?;
        if self.required_capabilities.iter().any(|required| {
            !descriptor
                .capabilities
                .iter()
                .any(|declared| &declared.name == required)
        }) {
            return Err("invocation requires an undeclared capability");
        }
        Ok(())
    }
}

fn has_non_text_control(value: &str) -> bool {
    value
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

fn validate_relative_path(value: &str) -> Result<(), &'static str> {
    let path = Path::new(value);
    if value.is_empty()
        || value.len() > 4096
        || value.chars().any(char::is_control)
        || value.contains('\\')
        || path.is_absolute()
        || value.split('/').any(|component| {
            component.is_empty() || component == "." || component == ".." || component.contains(':')
        })
    {
        return Err("source path must be a bounded canonical relative path");
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> ContributionIdentity {
        ContributionIdentity {
            tenant: "tenant-a".into(),
            source_kind: SourceKind::Local,
            scope: Scope::Project,
            canonical_source: "skills/example/SKILL.md".into(),
            namespace: "local".into(),
            local_name: "example".into(),
            content_digest: "a".repeat(64),
            schema_version: SCHEMA_VERSION,
        }
    }

    #[test]
    fn validates_identity_and_rejects_path_escape() {
        assert!(identity().validate().is_ok());
        assert!(
            ContributionIdentity {
                local_name: "../escape".into(),
                ..identity()
            }
            .validate()
            .is_err()
        );
        assert!(
            ContributionIdentity {
                content_digest: "not-a-digest".into(),
                ..identity()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn declarations_are_not_authority() {
        let declaration = CapabilityDeclaration {
            name: "network".into(),
            required: true,
            reason: "fetch source".into(),
        };
        assert!(declaration.validate().is_ok());
        let descriptor = ContributionDescriptor {
            identity: identity(),
            display_name: "Example".into(),
            capabilities: vec![declaration],
        };
        assert!(descriptor.validate().is_ok());
    }

    #[test]
    fn prepared_invocation_validates_paths_and_snapshot_revision() {
        let preparation = InvocationPreparation {
            contribution: identity(),
            snapshot_revision: 4,
            original_arguments: "hello\nworld".into(),
            parsed_arguments: vec!["hello".into()],
            expanded_prompt: "inert\nmultiline prompt".into(),
            required_capabilities: vec!["model".into()],
            model_request: Some("model-x".into()),
            fork_request: None,
            inline_actions: vec![],
            source_path: Some("skills/example/SKILL.md".into()),
        };
        assert!(preparation.validate().is_ok());
        assert!(
            InvocationPreparation {
                source_path: Some("../secret".into()),
                ..preparation.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            InvocationPreparation {
                snapshot_revision: 0,
                ..preparation.clone()
            }
            .validate()
            .is_err()
        );

        let descriptor = ContributionDescriptor {
            identity: preparation.contribution.clone(),
            display_name: "Example".into(),
            capabilities: vec![CapabilityDeclaration {
                name: "model".into(),
                required: true,
                reason: "prepare a model request".into(),
            }],
        };
        let snapshot = ExtensionSnapshot {
            revision: 4,
            contributions: vec![descriptor],
            supported_capabilities: vec!["model".into()],
        };
        assert!(preparation.validate_against(&snapshot).is_ok());
        assert!(
            ExtensionSnapshot {
                contributions: vec![
                    snapshot.contributions[0].clone(),
                    snapshot.contributions[0].clone(),
                ],
                ..snapshot.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            InvocationPreparation {
                snapshot_revision: 5,
                ..preparation.clone()
            }
            .validate_against(&snapshot)
            .is_err()
        );
        assert!(
            InvocationPreparation {
                required_capabilities: vec!["network".into()],
                ..preparation
            }
            .validate_against(&snapshot)
            .is_err()
        );
    }
}
