//! Purpose: Define reusable, transport-neutral contracts for artifact access and execution.
//!
//! Invariants: These are data contracts and validators only. They do not persist data,
//! authenticate principals, enforce ACLs, host blobs, execute content, publish artifacts,
//! or revoke already-issued capabilities.
//!
//! Outbound module/file tree:
//! crates/jcode-base/src/artifacts/ports.rs
//! ├── external: anyhow [validation errors]
//! ├── external: serde [wire serialization]
//! └── crates/jcode-base/src/artifacts/schema.rs [opaque IDs and digest validation]
//!
//! Inbound consuming file tree:
//! crates/jcode-base/src/artifacts/ports.rs
//! └── crates/jcode-base/src/artifacts/mod.rs [public export]
//!
//! No runtime or application consumer exists in this checkout yet. Future repository,
//! application, hosted-service, and client adapters must treat these values as negotiated
//! inputs and perform their own authorization and effect handling.

use super::schema::{SCHEMA, valid_digest, valid_id};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactDescriptor {
    pub schema: u32,
    pub artifact: String,
    pub owner: String,
    pub kind: super::schema::Kind,
}

impl ArtifactDescriptor {
    pub fn validate(&self) -> Result<()> {
        if self.schema != SCHEMA {
            bail!("unsupported artifact descriptor schema");
        }
        valid_id(&self.artifact)?;
        valid_id(&self.owner)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VersionRef {
    pub artifact: String,
    pub revision: String,
    pub parent: Option<String>,
    pub owner: String,
}

impl VersionRef {
    pub fn validate(&self) -> Result<()> {
        valid_id(&self.artifact)?;
        valid_digest(&self.revision)?;
        if let Some(parent) = &self.parent {
            valid_digest(parent)?;
        }
        valid_id(&self.owner)?;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalRole {
    Owner,
    Editor,
    Viewer,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ShareGrant {
    pub grant_id: String,
    pub artifact: String,
    pub principal: String,
    pub role: PrincipalRole,
    pub acl_epoch: u64,
    pub expires_at_ms: Option<u64>,
    pub revoked: bool,
}

impl ShareGrant {
    pub fn validate(&self) -> Result<()> {
        valid_id(&self.grant_id)?;
        valid_id(&self.artifact)?;
        valid_id(&self.principal)?;
        if self.acl_epoch == 0 {
            bail!("ACL epoch must be non-zero");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    pub artifact: String,
    pub revision: String,
    pub principal: String,
    pub policy_epoch: u64,
    pub accepted_at_ms: u64,
}

impl Consent {
    pub fn validate(&self) -> Result<()> {
        valid_id(&self.artifact)?;
        valid_digest(&self.revision)?;
        valid_id(&self.principal)?;
        if self.policy_epoch == 0 {
            bail!("policy epoch must be non-zero");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeCapabilityGrant {
    pub grant_id: String,
    pub artifact: String,
    pub revision: String,
    pub capabilities: Vec<String>,
    pub acl_epoch: u64,
    pub expires_at_ms: u64,
}

impl RuntimeCapabilityGrant {
    pub fn validate(&self) -> Result<()> {
        valid_id(&self.grant_id)?;
        valid_id(&self.artifact)?;
        valid_digest(&self.revision)?;
        if self.capabilities.is_empty() || self.capabilities.iter().any(|v| v.is_empty()) {
            bail!("capability roster must not be empty");
        }
        if self.acl_epoch == 0 || self.expires_at_ms == 0 {
            bail!("capability grant epoch and expiry are required");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contracts_validate_bound_ids_epochs_and_expiry() {
        let version = VersionRef {
            artifact: "artifact-1".into(),
            revision: "a".repeat(64),
            parent: None,
            owner: "owner-1".into(),
        };
        assert!(version.validate().is_ok());

        let grant = ShareGrant {
            grant_id: "grant-1".into(),
            artifact: version.artifact.clone(),
            principal: "viewer-1".into(),
            role: PrincipalRole::Viewer,
            acl_epoch: 1,
            expires_at_ms: Some(100),
            revoked: false,
        };
        assert!(grant.validate().is_ok());
        assert!(
            ShareGrant {
                acl_epoch: 0,
                ..grant
            }
            .validate()
            .is_err()
        );

        let capability = RuntimeCapabilityGrant {
            grant_id: "runtime-1".into(),
            artifact: version.artifact,
            revision: version.revision,
            capabilities: vec!["render".into()],
            acl_epoch: 1,
            expires_at_ms: 100,
        };
        assert!(capability.validate().is_ok());
        assert!(
            RuntimeCapabilityGrant {
                capabilities: Vec::new(),
                ..capability
            }
            .validate()
            .is_err()
        );
    }
}
