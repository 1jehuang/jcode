//! Purpose: immutable validated command catalog and safe public help and callability projections.
//! Invariants: Catalog construction rejects ambiguous spellings and invalid grammar; availability never authorizes effects and migration-only commands remain uncallable.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/contracts.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/command/catalog.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/command/parse.rs
//! ├── crates/jcode-protocol/src/command/tests.rs
//! └── crates/jcode-protocol/src/command/validate.rs
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    UnsupportedVersion(CommandId),
    DuplicateId(CommandId),
    Collision(String),
    InvalidDescriptor(CommandId),
    InvalidSpelling(String),
    InvalidGrammar(CommandId),
}
#[derive(Debug, Clone)]
pub struct CommandCatalog {
    descriptors: BTreeMap<CommandId, CommandDescriptor>,
    spellings: BTreeMap<String, CommandId>,
}
impl CommandCatalog {
    pub fn new(entries: impl IntoIterator<Item = CommandDescriptor>) -> Result<Self, CatalogError> {
        let mut catalog = Self {
            descriptors: BTreeMap::new(),
            spellings: BTreeMap::new(),
        };
        for entry in entries {
            if entry.schema_version != COMMAND_SCHEMA_VERSION {
                return Err(CatalogError::UnsupportedVersion(entry.id));
            }
            if entry.id.0.is_empty()
                || !entry.id.0.contains('.')
                || entry.owner.is_empty()
                || entry.handler.is_empty()
                || entry.help_key.is_empty()
                || entry.error_schema.is_empty()
                || entry.targets.is_empty()
            {
                return Err(CatalogError::InvalidDescriptor(entry.id));
            }
            if catalog.descriptors.contains_key(&entry.id) {
                return Err(CatalogError::DuplicateId(entry.id));
            }
            let mut optional = false;
            let mut names = BTreeSet::new();
            for (index, arg) in entry.arguments.iter().enumerate() {
                if arg.name.is_empty()
                    || !names.insert(&arg.name)
                    || (optional && arg.required)
                    || (arg.repeated && index + 1 != entry.arguments.len())
                    || matches!(&arg.kind, ArgumentKind::Enum(values) if values.is_empty() || values.iter().collect::<BTreeSet<_>>().len() != values.len())
                {
                    return Err(CatalogError::InvalidGrammar(entry.id));
                }
                optional |= !arg.required;
            }
            for spelling in std::iter::once(&entry.canonical).chain(&entry.aliases) {
                if !valid_spelling(spelling) {
                    return Err(CatalogError::InvalidSpelling(spelling.clone()));
                }
                if catalog
                    .spellings
                    .insert(spelling.clone(), entry.id.clone())
                    .is_some()
                {
                    return Err(CatalogError::Collision(spelling.clone()));
                }
            }
            catalog.descriptors.insert(entry.id.clone(), entry);
        }
        Ok(catalog)
    }
    pub fn descriptors(&self) -> impl Iterator<Item = &CommandDescriptor> {
        self.descriptors.values()
    }
    pub fn lookup(&self, spelling: &str) -> Option<&CommandDescriptor> {
        self.spellings
            .get(spelling)
            .and_then(|id| self.descriptors.get(id))
    }
    pub(crate) fn longest_prefix<'a>(
        &'a self,
        input: &str,
    ) -> Option<(&'a str, &'a CommandDescriptor)> {
        self.spellings
            .iter()
            .filter(|(name, _)| {
                input.starts_with(name.as_str())
                    && input[name.len()..]
                        .chars()
                        .next()
                        .is_none_or(char::is_whitespace)
            })
            .max_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| b.cmp(a)))
            .map(|(name, id)| (name.as_str(), &self.descriptors[id]))
    }
    /// Only public descriptors are exported. Hidden aliases never leak via another entry.
    pub fn public_help(&self, capabilities: &[String]) -> Vec<(&CommandDescriptor, Availability)> {
        self.descriptors()
            .filter(|d| d.visibility == Visibility::Public)
            .filter(|d| d.compatibility != CompatibilityDisposition::Removed)
            .map(|d| (d, availability(d, capabilities, false)))
            .collect()
    }
    /// Stable ordering is independent of source registration order.
    pub fn export_public_json(&self, capabilities: &[String]) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.public_help(capabilities))
    }
}
fn valid_spelling(name: &str) -> bool {
    name.len() <= 256
        && name.starts_with('/')
        && name.len() > 1
        && !name.ends_with(' ')
        && !name.contains("  ")
        && name[1..]
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '?' | ' '))
}
/// This is advertisement, never authorization. Services revalidate at effect time.
pub fn availability(d: &CommandDescriptor, caps: &[String], internal: bool) -> Availability {
    let missing: Vec<_> = d
        .required_capabilities
        .iter()
        .filter(|c| !caps.contains(c))
        .cloned()
        .collect();
    let allowed = d.visibility != Visibility::Internal || internal;
    let removed = d.compatibility == CompatibilityDisposition::Removed;
    let migration_pending = matches!(
        d.compatibility,
        CompatibilityDisposition::LegacyOnly | CompatibilityDisposition::MigrationPending
    );
    let callable = allowed && !removed && !migration_pending && missing.is_empty();
    Availability {
        visible: d.visibility == Visibility::Public && !removed,
        callable,
        disabled_reason: if !allowed {
            Some(ErrorCode::Unauthorized)
        } else if removed || migration_pending || !missing.is_empty() {
            Some(ErrorCode::UnsupportedCapability)
        } else {
            None
        },
        unsupported_capabilities: if d.visibility == Visibility::Public {
            missing
        } else {
            vec![]
        },
        explanation_key: (!callable).then(|| "command.unavailable".into()),
    }
}
