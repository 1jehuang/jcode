//! Purpose: Carry provider identity and credential-change notices across the protocol.
//! Invariants: OAuth email Debug output is redacted and identity wrappers serialize transparently.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/auth_identity.rs
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/auth_identity.rs
//! └── crates/jcode-protocol/src/lib.rs

use serde::{Deserialize, Serialize};

/// Selected model-provider OAuth identity for the telemetry notice handshake.
/// Debug formatting must never disclose this personal information.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ProviderOAuthEmail(String);

impl ProviderOAuthEmail {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for ProviderOAuthEmail {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderOAuthEmail([REDACTED])")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct AuthProviderId(pub String);
impl AuthProviderId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct RuntimeProviderKey(pub String);
impl RuntimeProviderKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct CatalogNamespace(pub String);
impl CatalogNamespace {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthCredentialSource {
    ApiKeyFile,
    ProcessEnv,
    OAuthTokenStore,
    ExternalImport,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    TuiPasteApiKey,
    RemoteTuiPasteApiKey,
    CliLogin,
    EnvFilePreseeded,
    ProcessEnvPreseeded,
    OAuthBrowser,
    DeviceCode,
    ExternalImport,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthChanged {
    pub provider: AuthProviderId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<AuthCredentialSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_runtime: Option<RuntimeProviderKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_catalog_namespace: Option<CatalogNamespace>,
}

impl AuthChanged {
    pub fn new(provider: impl Into<String>) -> Self {
        Self {
            provider: AuthProviderId::new(provider),
            credential_source: None,
            auth_method: None,
            expected_runtime: None,
            expected_catalog_namespace: None,
        }
    }
}
