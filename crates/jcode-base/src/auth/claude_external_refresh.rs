//! Purpose: retain approved Claude sources and coordinate verified grant successors.
use super::*;
use crate::auth::external::ExternalAuthSource;
use crate::auth::oauth::OAuthTokens;
use std::collections::{BTreeMap, BTreeSet};

const FILE: &str = "claude-external-refresh.json";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Claude(ExternalClaudeAuthSource),
    Other(ExternalAuthSource),
    Native,
}

// Foreign stores stay read-only; matched saved grants publish through their existing CAS.
#[derive(Clone)]
pub struct ExternalClaudeRefreshSource {
    source: Source,
    key: String,
    original: ClaudeCredentials,
    saved: Option<Box<SavedRefresh>>,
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

pub(super) fn fingerprint(parts: &[&[u8]]) -> String {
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

    fn credentials_matching(
        self,
        matches: impl Fn(&ClaudeCredentials) -> bool,
    ) -> Result<ClaudeCredentials> {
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
        let current = match self {
            Self::Claude(ExternalClaudeAuthSource::ClaudeCode) => {
                Some(load_claude_code_credentials()?).filter(&matches)
            }
            Self::Native => load_claude_code_env_credentials().filter(&matches),
            Self::Claude(ExternalClaudeAuthSource::OpenCode) | Self::Other(_) => {
                let source = match self {
                    Self::Other(source) => source,
                    _ => ExternalAuthSource::OpenCode,
                };
                let credentials =
                    |tokens: crate::auth::external::ExternalOAuthTokens| ClaudeCredentials {
                        access_token: tokens.access_token,
                        refresh_token: tokens.refresh_token,
                        expires_at: tokens.expires_at,
                        scopes: Vec::new(),
                        subscription_type: None,
                    };
                crate::auth::external::find_approved_anthropic_oauth_tokens(source, |tokens| {
                    matches(&credentials(tokens.clone()))
                })
                .map(credentials)
            }
        };
        current.context("Claude external login changed; refresh was not saved")
    }

    fn validate(self, original: &ClaudeCredentials) -> Result<()> {
        self.credentials_matching(|current| {
            current.access_token == original.access_token
                && current.refresh_token == original.refresh_token
        })
        .map(|_| ())
    }
}

pub(super) fn resolve(
    source: Source,
    mut credentials: ClaudeCredentials,
) -> Result<(ClaudeCredentials, ClaudeRefreshSource)> {
    let key = source_key(source, &credentials)?;
    let original = credentials.clone();
    let auth = load_auth_file()?;
    let bound = auth
        .grant_lineage
        .as_ref()
        .is_some_and(|lineage| lineage.links.contains_key(&key));
    if !bound {
        let stored = migrate_legacy_grant(&original.refresh_token)?;
        if let Some(tokens) = stored.get(&key) {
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
        credentials = overlay_successor(&stored, credentials)?;
    }
    let saved = grant_lineage::source_account(&auth, &key, &original, &credentials)?;
    let saved = match saved {
        Some(account) => {
            source.validate(&original)?;
            if bound
                || credentials.refresh_token == original.refresh_token
                || account.refresh != original.refresh_token
            {
                credentials = grant_lineage::credentials(&account);
            }
            Some(Box::new(SavedRefresh::capture(&auth, account)?))
        }
        None => None,
    };
    Ok((
        credentials,
        ClaudeRefreshSource::External(ExternalClaudeRefreshSource {
            source,
            key,
            original,
            saved,
        }),
    ))
}

impl ExternalClaudeRefreshSource {
    pub(in crate::auth) fn attach_new_saved(
        &self,
        auth: &mut JcodeAuthFile,
        tokens: &OAuthTokens,
    ) -> Result<()> {
        let current = self.reload()?;
        anyhow::ensure!(
            current.access_token == tokens.access_token
                && current.refresh_token == tokens.refresh_token,
            "Claude validation successor changed before publication"
        );
        let account = grant_lineage::source_account(auth, &self.key, &self.original, &current)?
            .context("Claude validation successor is unavailable")?;
        grant_lineage::attach_source(
            auth,
            &self.key,
            &account,
            &grant_key(&self.original.refresh_token)?,
        )
    }

    pub(in crate::auth) fn is_original_generation(&self, current: &ClaudeCredentials) -> bool {
        current.access_token == self.original.access_token
            && current.refresh_token == self.original.refresh_token
    }

    pub(in crate::auth) fn flight_key(&self, refresh: &str) -> Result<String> {
        Ok(format!("claude-grant:{}", grant_key(refresh)?))
    }

    #[cfg(test)]
    pub(in crate::auth) fn legacy_key_for_test(&self) -> &str {
        &self.key
    }

    pub(in crate::auth) fn has_saved_grant(&self) -> bool {
        self.saved.is_some()
    }

    pub(in crate::auth) fn promoted(&self) -> Result<Option<Self>> {
        if self.saved.is_some() {
            return Ok(None);
        }
        self.source.validate(&self.original)?;
        let (_, ClaudeRefreshSource::External(current)) =
            resolve(self.source, self.original.clone())?
        else {
            anyhow::bail!("Claude source changed")
        };
        anyhow::ensure!(current.key == self.key, "Claude source home changed");
        Ok(current.saved.is_some().then_some(current))
    }

    pub(in crate::auth) fn bind_saved(&self) -> Result<SavedRefresh> {
        let _lock =
            crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
        self.source.validate(&self.original)?;
        let current = self.reload()?;
        let flight = match grant_lineage::source_flight(&self.key)? {
            Some(flight) => flight,
            None => grant_key(if self.original.refresh_token.is_empty() {
                &current.refresh_token
            } else {
                &self.original.refresh_token
            })?,
        };
        let saved = grant_lineage::bind_source(&self.key, &self.original, &current, &flight, None)?;
        self.source.validate(&self.original)?;
        Ok(saved)
    }

    pub(in crate::auth) fn reload(&self) -> Result<ClaudeCredentials> {
        self.source.validate(&self.original).map_err(|_| {
            anyhow::anyhow!("Claude external login or approval changed; refresh was not saved")
        })?;
        if let Some(saved) = &self.saved {
            anyhow::ensure!(
                source_key(self.source, &self.original)? == self.key,
                "Claude source home changed"
            );
            let current = saved.reload_source(&self.key, &self.original)?;
            if grant_lineage::source_flight(&self.key)?.is_some() {
                return Ok(grant_lineage::credentials(&current));
            }
            // An unbound old overlay successor is recovered atomically during saved preflight.
            let (credentials, proof) = resolve(self.source, self.original.clone())?;
            anyhow::ensure!(
                matches!(proof,ClaudeRefreshSource::External(proof) if proof.key == self.key && proof.saved.is_some()),
                "Claude source grant changed"
            );
            return Ok(credentials);
        }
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
        let home = crate::storage::jcode_dir()?;
        let _account_lock = crate::auth::account_store::lock_store(&home, "auth.json")?;
        let _lock = crate::auth::account_store::lock_store(&home, FILE)?;
        let current = self.reload()?;
        let shared = self.saved.is_some() || self.promoted()?.is_some();
        anyhow::ensure!(
            current.refresh_token == expected.refresh_token
                && (shared || current.access_token == expected.access_token),
            "Claude external refresh was superseded; refreshed tokens were not saved"
        );
        anyhow::ensure!(
            !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
            "Claude external refresh returned empty credentials"
        );
        if shared {
            grant_lineage::bind_source(
                &self.key,
                &self.original,
                expected,
                &grant_key(&expected.refresh_token)?,
                Some((expected, tokens)),
            )?;
            return Ok(());
        }
        let mut stored = rotations()?;
        stored.insert(
            format!("grant:{}", grant_key(&expected.refresh_token)?),
            tokens.clone(),
        );
        crate::storage::write_json_secret(&path()?, &stored)?;
        Ok(())
    }
}

pub(super) fn grant_key(refresh: &str) -> Result<String> {
    grant_key_at(&crate::storage::jcode_dir()?, refresh)
}

pub(super) fn grant_key_at(home: &std::path::Path, refresh: &str) -> Result<String> {
    anyhow::ensure!(!refresh.is_empty(), "No Claude refresh token");
    Ok(fingerprint(&[
        home.join(FILE).as_os_str().as_encoded_bytes(),
        b"claude-grant",
        refresh.as_bytes(),
    ]))
}

fn overlay_successor(
    stored: &BTreeMap<String, OAuthTokens>,
    mut current: ClaudeCredentials,
) -> Result<ClaudeCredentials> {
    if current.refresh_token.is_empty() {
        return Ok(current);
    }
    let mut visited = BTreeSet::new();
    while let Some(tokens) = stored.get(&format!("grant:{}", grant_key(&current.refresh_token)?)) {
        anyhow::ensure!(
            visited.insert(current.refresh_token.clone())
                && !tokens.access_token.is_empty()
                && !tokens.refresh_token.is_empty(),
            "Invalid external Claude grant lineage"
        );
        let same_grant = current.refresh_token == tokens.refresh_token;
        current.access_token = tokens.access_token.clone();
        current.refresh_token = tokens.refresh_token.clone();
        current.expires_at = tokens.expires_at;
        if !tokens.scopes.is_empty() {
            current.scopes = tokens.scopes.clone();
        }
        if same_grant {
            break;
        }
    }
    Ok(current)
}

fn source_key(source: Source, credentials: &ClaudeCredentials) -> Result<String> {
    Ok(fingerprint(&[
        path()?.as_os_str().as_encoded_bytes(),
        source.id().as_bytes(),
        source.path()?.as_os_str().as_encoded_bytes(),
        credentials.access_token.as_bytes(),
        credentials.refresh_token.as_bytes(),
    ]))
}

fn sources() -> impl Iterator<Item = Source> {
    [
        Source::Claude(ExternalClaudeAuthSource::ClaudeCode),
        Source::Native,
        Source::Claude(ExternalClaudeAuthSource::OpenCode),
    ]
    .into_iter()
    .chain(
        crate::auth::external::detected_sources()
            .into_iter()
            .filter(|s| *s != ExternalAuthSource::OpenCode)
            .map(Source::Other),
    )
}

fn migrate_legacy_grant(refresh: &str) -> Result<BTreeMap<String, OAuthTokens>> {
    let mut stored = rotations()?;
    if refresh.is_empty() || stored.keys().all(|key| key.starts_with("grant:")) {
        return Ok(stored);
    }
    let key = format!("grant:{}", grant_key(refresh)?);
    if stored.contains_key(&key) {
        return Ok(stored);
    }
    let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, FILE)?;
    stored = rotations()?;
    if stored.contains_key(&key) {
        return Ok(stored);
    }
    let mut successor: Option<OAuthTokens> = None;
    let mut witnesses = Vec::new();
    for source in sources() {
        let mut seen = BTreeSet::new();
        while let Ok(original) = source.credentials_matching(|original| {
            original.refresh_token == refresh
                && !seen.contains(&(
                    original.access_token.clone(),
                    original.refresh_token.clone(),
                ))
        }) {
            seen.insert((
                original.access_token.clone(),
                original.refresh_token.clone(),
            ));
            if let Some(tokens) = stored.get(&source_key(source, &original)?) {
                anyhow::ensure!(
                    !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
                    "Invalid old external Claude rotation"
                );
                anyhow::ensure!(
                    successor
                        .as_ref()
                        .is_none_or(|old| old.access_token == tokens.access_token
                            && old.refresh_token == tokens.refresh_token),
                    "Conflicting old external Claude successors"
                );
                successor = Some(tokens.clone());
                witnesses.push((source, original));
            }
        }
    }
    if let Some(tokens) = successor {
        for (source, original) in witnesses {
            source.validate(&original)?;
        }
        stored.insert(key, tokens);
        crate::storage::write_json_secret(&path()?, &stored)?;
    }
    Ok(stored)
}

pub(super) fn prepare_matching_sources(account: &AnthropicAccount) -> Result<()> {
    for source in sources() {
        let mut seen = BTreeSet::new();
        while let Ok(original) = source.credentials_matching(|original| {
            ((!original.refresh_token.is_empty() && original.refresh_token == account.refresh)
                || (!original.access_token.is_empty() && original.access_token == account.access))
                && !seen.contains(&(
                    original.access_token.clone(),
                    original.refresh_token.clone(),
                ))
        }) {
            seen.insert((
                original.access_token.clone(),
                original.refresh_token.clone(),
            ));
            let key = source_key(source, &original)?;
            let auth = load_auth_file()?;
            if auth
                .grant_lineage
                .as_ref()
                .and_then(|l| l.links.get(&key))
                .is_some_and(Option::is_none)
            {
                continue;
            }
            let (_, ClaudeRefreshSource::External(proof)) = resolve(source, original)? else {
                anyhow::bail!("Claude source changed")
            };
            proof.bind_saved()?;
        }
    }
    Ok(())
}
