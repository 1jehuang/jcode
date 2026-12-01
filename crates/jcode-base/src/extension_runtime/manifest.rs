//! Purpose: Parse staged import bytes and adapt loaded native SkillRegistry skills into immutable digest-bound skill and agent snapshots with field-level diagnostics.
//! Invariants: Parsing is strict and inert; unknown or unenforceable fields block activation and are never silently dropped.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_ports.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/restriction.rs
//! ├── crates/jcode-base/src/skill.rs
//! ├── crates/jcode-import-core/src/staging.rs
//! ├── external: serde_json [runtime]
//! ├── external: serde_yaml [runtime]
//! ├── external: sha2 [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! ├── crates/jcode-base/src/extension_runtime/native.rs
//! └── crates/jcode-base/src/extension_runtime/publication.rs

use super::restriction::{ToolCeiling, parse_tool_list};
use super::{Diagnostic, Severity};
use crate::extension_ports::{
    CapabilityDeclaration, ContributionDescriptor, ContributionIdentity, SCHEMA_VERSION, Scope,
    SourceKind,
};
use crate::skill::SkillRegistry;
use jcode_import_core::staging::{ImportPlan, StagedFile};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Capabilities this runtime itself enforces when it prepares an activation.
pub(crate) const ENFORCED_CAPABILITIES: [&str; 3] = [
    "agent.tool-restrictions",
    "skill.allowed-tools",
    "skill.user-invocation-only",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContributionKind {
    Skill,
    Agent,
}

/// Provenance supplied by the import owner; never inferred from file content.
#[derive(Debug, Clone)]
pub struct StageContext {
    pub tenant: String,
    pub scope: Scope,
    pub namespace: String,
}

/// Immutable parse of one staged file, bound to the digest of its exact bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributionSnapshot {
    kind: ContributionKind,
    descriptor: ContributionDescriptor,
    canonical_root: PathBuf,
    body: String,
    ceiling: ToolCeiling,
    user_invocation_only: bool,
}

impl ContributionSnapshot {
    pub fn kind(&self) -> ContributionKind {
        self.kind
    }
    pub fn descriptor(&self) -> &ContributionDescriptor {
        &self.descriptor
    }
    pub fn name(&self) -> &str {
        &self.descriptor.identity.local_name
    }
    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }
    /// Inert instruction text. Nothing here is executed.
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn ceiling(&self) -> &ToolCeiling {
        &self.ceiling
    }
    pub fn user_invocation_only(&self) -> bool {
        self.user_invocation_only
    }
}

/// Staged, validated but unpublished contribution set. Staging needs no trust.
#[derive(Debug, Clone, Default)]
pub struct Candidate {
    contributions: Vec<ContributionSnapshot>,
    diagnostics: Vec<Diagnostic>,
}

impl Candidate {
    pub fn contributions(&self) -> &[ContributionSnapshot] {
        &self.contributions
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Parse the plan's in-memory bytes. Reads only the root's canonical path.
    pub fn add_plan(&mut self, plan: &ImportPlan, context: &StageContext) {
        let root = match plan.source_root().canonicalize() {
            Ok(root) => root,
            Err(error) => {
                return self.block("root-unresolved", ".", None, error.to_string());
            }
        };
        for file in plan.files() {
            let Some(path) = file.relative_path().to_str().map(|p| p.replace('\\', "/")) else {
                self.block("non-utf8-path", "?", None, "relative path is not UTF-8");
                continue;
            };
            if let Some(snapshot) = self.parse(&root, &path, file, context) {
                self.push_unique(snapshot, &path);
            }
        }
    }

    /// Adapt already loaded native `SkillRegistry` skills. Nothing is re-read
    /// from disk; the digest binds the parsed fields the registry holds.
    pub fn add_registry(&mut self, registry: &SkillRegistry, context: &StageContext) {
        for skill in registry.list() {
            let fallback = skill.path.display().to_string();
            let located = (|| {
                let file = skill.path.file_name()?.to_str()?;
                let dir = skill.path.parent()?;
                let root = dir.parent()?.canonicalize().ok()?;
                Some((root, format!("{}/{file}", dir.file_name()?.to_str()?)))
            })();
            let Some((root, path)) = located else {
                self.block(
                    "root-unresolved",
                    &fallback,
                    None,
                    "skill path has no canonical root",
                );
                continue;
            };
            let allowed = match &skill.allowed_tools {
                Some(tools) => match parse_tool_list(&tools.clone().into()) {
                    Ok(tools) => Some(tools),
                    Err(message) => {
                        self.block(
                            "unenforceable-restriction",
                            &path,
                            Some("allowed-tools"),
                            message,
                        );
                        continue;
                    }
                },
                None => None,
            };
            let encoded = serde_json::to_vec(&(
                "jcode.native-skill.v1",
                &skill.name,
                &skill.description,
                &skill.content,
                &skill.allowed_tools,
                skill.disable_model_invocation,
            ))
            .unwrap_or_default();
            let ceiling = ToolCeiling::new(allowed, BTreeSet::new());
            let descriptor = ContributionDescriptor {
                identity: ContributionIdentity {
                    tenant: context.tenant.clone(),
                    source_kind: SourceKind::Local,
                    scope: context.scope,
                    canonical_source: path.clone(),
                    namespace: context.namespace.clone(),
                    local_name: skill.name.clone(),
                    content_digest: format!("{:x}", Sha256::digest(encoded)),
                    schema_version: SCHEMA_VERSION,
                },
                display_name: skill.name.clone(),
                capabilities: capabilities(
                    ContributionKind::Skill,
                    &ceiling,
                    skill.disable_model_invocation,
                ),
            };
            if let Err(message) = descriptor.validate() {
                self.block("identity-invalid", &path, None, message);
                continue;
            }
            let snapshot = ContributionSnapshot {
                kind: ContributionKind::Skill,
                descriptor,
                canonical_root: root,
                body: skill.content.clone(),
                ceiling,
                user_invocation_only: skill.disable_model_invocation,
            };
            self.push_unique(snapshot, &path);
        }
    }

    fn push_unique(&mut self, snapshot: ContributionSnapshot, path: &str) {
        let duplicate = self.contributions.iter().find(|other| {
            other.kind == snapshot.kind
                && other.descriptor.identity.namespace == snapshot.descriptor.identity.namespace
                && other.name() == snapshot.name()
        });
        if let Some(other) = duplicate {
            // Withhold both sides: partial publication must not pick a winner.
            let first = other.descriptor.identity.canonical_source.clone();
            let message = format!("{:?} {:?} is staged twice", snapshot.kind, snapshot.name());
            self.block("collision", &first, Some("name"), message.clone());
            self.block("collision", path, Some("name"), message);
        } else {
            self.contributions.push(snapshot);
        }
    }

    fn block(
        &mut self,
        code: &'static str,
        path: &str,
        field: Option<&str>,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Blocking,
            code,
            path,
            field,
            message,
        ));
    }

    fn parse(
        &mut self,
        root: &Path,
        path: &str,
        file: &StagedFile,
        context: &StageContext,
    ) -> Option<ContributionSnapshot> {
        let source = Path::new(path);
        let parent_name = source
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        let kind = if source.file_name().is_some_and(|name| name == "SKILL.md") {
            ContributionKind::Skill
        } else if parent_name == Some("agents") && source.extension().is_some_and(|e| e == "md") {
            ContributionKind::Agent
        } else {
            let message = "not an activatable skill or agent; staged only";
            self.diagnostics.push(Diagnostic::new(
                Severity::Info,
                "not-activatable",
                path,
                None,
                message,
            ));
            return None;
        };
        let digest = format!("{:x}", Sha256::digest(file.bytes()));
        if file.source_digest() != format!("sha256:{digest}") {
            self.block(
                "digest-mismatch",
                path,
                None,
                "staged digest differs from staged bytes",
            );
            return None;
        }
        let Ok(text) = std::str::from_utf8(file.bytes()) else {
            self.block("not-utf8", path, None, "content is not UTF-8");
            return None;
        };
        let (fields, body) = match split_frontmatter(text) {
            Ok(parts) => parts,
            Err(message) => {
                self.block("frontmatter-invalid", path, None, message);
                return None;
            }
        };
        let errors_before = self.blocking_count();
        let mut name = None;
        let mut allowed = None;
        let mut denied = BTreeSet::new();
        let mut user_invocation_only = false;
        for (key, value) in &fields {
            let Some(key) = key.as_str() else {
                self.block(
                    "frontmatter-invalid",
                    path,
                    None,
                    "frontmatter keys must be strings",
                );
                continue;
            };
            let field = Some(key);
            match (kind, key) {
                (_, "name") => match value.as_str() {
                    Some(text) => name = Some(text.to_owned()),
                    None => self.block("field-type", path, field, "name must be a string"),
                },
                (_, "description") if value.is_string() => {}
                (ContributionKind::Skill, "allowed-tools") | (ContributionKind::Agent, "tools") => {
                    match parse_tool_list(value) {
                        Ok(tools) => allowed = Some(tools),
                        Err(message) => {
                            self.block("unenforceable-restriction", path, field, message)
                        }
                    }
                }
                (ContributionKind::Agent, "disallowedTools") => match parse_tool_list(value) {
                    Ok(tools) => denied = tools,
                    Err(message) => self.block("unenforceable-restriction", path, field, message),
                },
                (ContributionKind::Skill, "disable-model-invocation") => match value.as_bool() {
                    Some(flag) => user_invocation_only = flag,
                    None => self.block("field-type", path, field, "must be a boolean"),
                },
                (ContributionKind::Skill, "argument-hint" | "license" | "metadata" | "version")
                | (ContributionKind::Agent, "color") => {}
                _ => {
                    // Unknown fields may affect execution, so they block rather than vanish.
                    let mut raw = serde_yaml::to_string(value).unwrap_or_default();
                    raw.truncate(raw.floor_char_boundary(200));
                    let message =
                        format!("unsupported or unknown field; raw value: {}", raw.trim());
                    self.block("unsupported-field", path, field, message);
                }
            }
        }
        if self.blocking_count() > errors_before {
            return None;
        }
        let name = name.or_else(|| match kind {
            ContributionKind::Skill => parent_name.map(str::to_owned),
            ContributionKind::Agent => source.file_stem()?.to_str().map(str::to_owned),
        })?;
        let ceiling = ToolCeiling::new(allowed, denied);
        let descriptor = ContributionDescriptor {
            identity: ContributionIdentity {
                tenant: context.tenant.clone(),
                source_kind: SourceKind::Imported,
                scope: context.scope,
                canonical_source: path.to_owned(),
                namespace: context.namespace.clone(),
                local_name: name.clone(),
                content_digest: digest,
                schema_version: SCHEMA_VERSION,
            },
            display_name: name,
            capabilities: capabilities(kind, &ceiling, user_invocation_only),
        };
        if let Err(message) = descriptor.validate() {
            self.block("identity-invalid", path, None, message);
            return None;
        }
        Some(ContributionSnapshot {
            kind,
            descriptor,
            canonical_root: root.to_path_buf(),
            body,
            ceiling,
            user_invocation_only,
        })
    }

    fn blocking_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Blocking)
            .count()
    }
}

/// Capabilities this runtime must enforce for the declared restrictions.
fn capabilities(
    kind: ContributionKind,
    ceiling: &ToolCeiling,
    user_invocation_only: bool,
) -> Vec<CapabilityDeclaration> {
    let mut capabilities = Vec::new();
    for (needed, capability) in [
        (
            kind == ContributionKind::Skill && ceiling.is_restrictive(),
            "skill.allowed-tools",
        ),
        (
            kind == ContributionKind::Agent && ceiling.is_restrictive(),
            "agent.tool-restrictions",
        ),
        (user_invocation_only, "skill.user-invocation-only"),
    ] {
        if needed {
            capabilities.push(CapabilityDeclaration {
                name: capability.to_owned(),
                required: true,
                reason: "Declared restriction enforced at activation".to_owned(),
            });
        }
    }
    capabilities
}

/// Strict split: imported content gets no lenient YAML fallback.
fn split_frontmatter(text: &str) -> Result<(serde_yaml::Mapping, String), String> {
    let text = text.trim_start_matches('\u{feff}');
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .ok_or("missing YAML frontmatter")?;
    let (yaml, body) = if let Some(body) = rest.strip_prefix("---") {
        ("", body)
    } else {
        let end = rest.find("\n---").ok_or("unclosed frontmatter")?;
        (&rest[..end], &rest[end + 4..])
    };
    let body = body
        .split_once('\n')
        .map_or("", |(_, body)| body)
        .trim()
        .to_owned();
    match serde_yaml::from_str::<serde_yaml::Value>(yaml).map_err(|e| e.to_string())? {
        serde_yaml::Value::Mapping(fields) => Ok((fields, body)),
        serde_yaml::Value::Null => Ok((serde_yaml::Mapping::new(), body)),
        _ => Err("frontmatter must be a mapping".to_owned()),
    }
}
