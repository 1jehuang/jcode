//! Purpose: retain source-bound Claude rotations without changing saved or external stores.
use super::*;
use crate::auth::external::ExternalAuthSource;
use crate::auth::oauth::OAuthTokens;
use std::collections::BTreeMap;

const FILE: &str = "claude-external-refresh.json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Claude(ExternalClaudeAuthSource),
    Other(ExternalAuthSource),
    Native,
}

// External stores stay read-only; retain rotations here without changing saved logins.
#[derive(Clone)]
pub struct ExternalClaudeRefreshSource {
    source: Source,
    key: String,
    original: ClaudeCredentials,
}

fn path() -> Result<PathBuf> {
    Ok(crate::storage::jcode_dir()?.join(FILE))
}

fn rotations() -> Result<BTreeMap<String, OAuthTokens>> {
    let path = path()?;
    if !path.try_exists()? {
        return Ok(BTreeMap::new());
    }
    crate::storage::harden_secret_file_permissions(&path);
    // Deserialize errors can contain credential values.
    crate::storage::read_json(&path)
        .map_err(|_| anyhow::anyhow!("Could not read refreshed external Claude credentials"))
}

fn fingerprint(parts: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    hex::encode(digest.finalize())
}

impl Source {
    fn id(self) -> &'static str {
        match self {
            Self::Claude(source) => source.source_id(),
            Self::Other(source) => source.source_id(),
            Self::Native => CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID,
        }
    }

    fn path(self) -> Result<PathBuf> {
        match self {
            Self::Claude(source) => source.path(),
            Self::Other(source) => source.path(),
            Self::Native => Ok(PathBuf::from(CLAUDE_CODE_OAUTH_TOKEN_ENV)),
        }
    }

    fn validate(self, original: &ClaudeCredentials) -> Result<()> {
        use crate::config::Config;
        let path = self.path()?;
        let allowed = if self == Self::Native {
            native_source_allowed()
        } else {
            Config::external_auth_source_allowed_for_path(self.id(), &path)
                || matches!(self, Self::Claude(ExternalClaudeAuthSource::OpenCode))
                    && Config::external_auth_source_allowed_for_path(
                        crate::auth::external::OPENCODE_AUTH_JSON_SOURCE_ID,
                        &path,
                    )
                || matches!(self, Self::Other(ExternalAuthSource::OpenCode))
                    && Config::external_auth_source_allowed_for_path(OPENCODE_AUTH_SOURCE_ID, &path)
        };
        anyhow::ensure!(
            allowed,
            "Claude external login approval changed; refresh was not saved"
        );
        let matches = |current: &ClaudeCredentials| {
            current.access_token == original.access_token
                && current.refresh_token == original.refresh_token
        };
        let unchanged = match self {
            Self::Claude(ExternalClaudeAuthSource::ClaudeCode) => {
                matches(&load_claude_code_credentials()?)
            }
            Self::Native => load_claude_code_env_credentials()
                .as_ref()
                .is_some_and(matches),
            Self::Claude(ExternalClaudeAuthSource::OpenCode) | Self::Other(_) => {
                let source = match self {
                    Self::Other(source) => source,
                    _ => ExternalAuthSource::OpenCode,
                };
                crate::auth::external::find_approved_anthropic_oauth_tokens(source, |tokens| {
                    tokens.access_token == original.access_token
                        && tokens.refresh_token == original.refresh_token
                })
                .is_some()
            }
        };
        anyhow::ensure!(
            unchanged,
            "Claude external login changed; refresh was not saved"
        );
        Ok(())
    }
}

pub(super) fn resolve(
    source: Source,
    mut credentials: ClaudeCredentials,
) -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let file = path()?;
    let source_path = source.path()?;
    let key = fingerprint(&[
        file.as_os_str().as_encoded_bytes(),
        source.id().as_bytes(),
        source_path.as_os_str().as_encoded_bytes(),
        credentials.access_token.as_bytes(),
        credentials.refresh_token.as_bytes(),
    ]);
    let original = credentials.clone();
    if let Some(tokens) = rotations()?.get(&key) {
        anyhow::ensure!(
            !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
            "Stored external Claude rotation is invalid"
        );
        credentials.access_token = tokens.access_token.clone();
        credentials.refresh_token = tokens.refresh_token.clone();
        credentials.expires_at = tokens.expires_at;
        if !tokens.scopes.is_empty() {
            credentials.scopes = tokens.scopes.clone();
        }
    }
    Ok((
        credentials,
        ClaudeRefreshSource::External(ExternalClaudeRefreshSource {
            source,
            key,
            original,
        }),
    ))
}

impl ExternalClaudeRefreshSource {
    pub(in crate::auth) fn capture_tokens(access: &str, refresh: &str) -> Result<Self> {
        let original = ClaudeCredentials {
            access_token: access.to_owned(),
            refresh_token: refresh.to_owned(),
            expires_at: 0,
            scopes: Vec::new(),
            subscription_type: None,
        };
        let sources = [
            Source::Claude(ExternalClaudeAuthSource::ClaudeCode),
            Source::Native,
            Source::Claude(ExternalClaudeAuthSource::OpenCode),
        ]
        .into_iter()
        .chain(
            crate::auth::external::detected_sources()
                .into_iter()
                .filter(|source| *source != ExternalAuthSource::OpenCode)
                .map(Source::Other),
        );
        let mut captured = None;
        for source in sources {
            if source.validate(&original).is_ok() {
                anyhow::ensure!(
                    captured.is_none(),
                    "Claude external refresh source is ambiguous; reload the selected login"
                );
                let (_, proof) = resolve(source, original.clone())?;
                if let ClaudeRefreshSource::External(proof) = proof {
                    captured = Some(proof);
                }
            }
        }
        captured.context("Claude external login or approval changed before refresh")
    }

    pub(in crate::auth) fn is_original_generation(&self, current: &ClaudeCredentials) -> bool {
        current.access_token == self.original.access_token
            && current.refresh_token == self.original.refresh_token
    }

    pub(in crate::auth) fn flight_key(&self) -> String {
        format!("claude-external:{}", self.key)
    }

    pub(in crate::auth) fn reload(&self) -> Result<ClaudeCredentials> {
        self.source.validate(&self.original).map_err(|_| {
            anyhow::anyhow!("Claude external login or approval changed; refresh was not saved")
        })?;
        let (credentials, current) = resolve(self.source, self.original.clone())?;
        anyhow::ensure!(
            matches!(current, ClaudeRefreshSource::External(current) if current.key == self.key),
            "Claude external login changed; refresh was not saved"
        );
        Ok(credentials)
    }

    pub(in crate::auth) fn commit(
        &self,
        expected: &ClaudeCredentials,
        tokens: &OAuthTokens,
    ) -> Result<()> {
        let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, FILE)?;
        let current = self.reload()?;
        anyhow::ensure!(
            current.access_token == expected.access_token
                && current.refresh_token == expected.refresh_token,
            "Claude external refresh was superseded; refreshed tokens were not saved"
        );
        anyhow::ensure!(
            !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
            "Claude external refresh returned empty credentials"
        );
        let mut stored = rotations()?;
        stored.insert(self.key.clone(), tokens.clone());
        crate::storage::write_json_secret(&path()?, &stored)?;
        Ok(())
    }
}
