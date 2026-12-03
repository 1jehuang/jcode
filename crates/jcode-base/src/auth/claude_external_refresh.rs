//! Purpose: retain approved Claude sources and share saved-grant rotations by record ID.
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Rotation {
    #[serde(flatten)]
    tokens: OAuthTokens,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    saved_pin: Option<jcode_provider_core::AccountPin>,
}

// Foreign stores stay read-only. A matched saved record is the token authority.
#[derive(Clone)]
pub struct ExternalClaudeRefreshSource {
    source: Source,
    key: String,
    original: ClaudeCredentials,
    saved_pin: Option<jcode_provider_core::AccountPin>,
}

fn path() -> Result<PathBuf> {
    Ok(crate::storage::jcode_dir()?.join(FILE))
}

fn rotations() -> Result<BTreeMap<String, Rotation>> {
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
    source.validate(&original)?;
    let home = crate::storage::jcode_dir()?;
    let _account_lock = crate::auth::account_store::lock_store(&home, "auth.json")?;
    let _overlay_lock = crate::auth::account_store::lock_store(&home, FILE)?;
    let mut all = rotations()?;
    let stored = all.get(&key).cloned();
    if let Some(Rotation {
        tokens,
        saved_pin: Some(_),
    }) = &stored
    {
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
    } else if !original.refresh_token.is_empty() {
        migrate_grant(source, &original.refresh_token, &mut all)?;
        follow_grant(&mut credentials, &all)?;
    }
    let saved_pin = match stored
        .as_ref()
        .and_then(|rotation| rotation.saved_pin.clone())
    {
        Some(pin) => Some(pin),
        None => {
            let accounts = list_accounts()?;
            let mut matching = accounts.iter().filter(|account| {
                token_matches(&credentials, &account.access, &account.refresh)
                    || token_matches(&original, &account.access, &account.refresh)
            });
            let account = matching.next();
            anyhow::ensure!(
                matching.next().is_none(),
                "Claude external saved grant is ambiguous"
            );
            account
                .map(|account| crate::auth::account_pins::claude_pin(&account.label))
                .transpose()?
        }
    };
    if let Some(pin) = &saved_pin {
        anyhow::ensure!(
            pin.record_id
                .as_deref()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
            "Claude external saved binding requires a record UUID"
        );
        source.validate(&original)?;
        let saved = crate::auth::account_pins::load_claude(pin)?.0;
        if credentials.refresh_token == original.refresh_token
            || saved.refresh_token != original.refresh_token
        {
            credentials = saved;
        }
    }
    Ok((
        credentials,
        ClaudeRefreshSource::External(ExternalClaudeRefreshSource {
            source,
            key,
            original,
            saved_pin,
        }),
    ))
}

impl ExternalClaudeRefreshSource {
    pub(in crate::auth) fn capture_login(
        credentials: &ClaudeCredentials,
        login: &crate::auth::claude_cli_completion::LoginSource,
    ) -> Result<Option<Self>> {
        use crate::auth::claude_cli_completion::LoginSource;
        let (source, original) = match login {
            LoginSource::File(path) => {
                let source = Source::Claude(ExternalClaudeAuthSource::ClaudeCode);
                anyhow::ensure!(source.path()? == *path, "Claude login source path changed");
                (source, load_claude_code_credentials()?)
            }
            LoginSource::Native => {
                let Some(original) = load_claude_code_env_credentials() else {
                    return Ok(None);
                };
                (Source::Native, original)
            }
        };
        let original_pair = credentials.access_token == original.access_token
            && credentials.refresh_token == original.refresh_token;
        let (current, ClaudeRefreshSource::External(proof)) = resolve(source, original)? else {
            anyhow::bail!("Claude login source changed")
        };
        anyhow::ensure!(
            original_pair
                || credentials.access_token == current.access_token
                    && credentials.refresh_token == current.refresh_token,
            "Claude login grant changed"
        );
        Ok(Some(proof))
    }

    pub(in crate::auth) fn capture_tokens(access: &str, refresh: &str) -> Result<Self> {
        Self::capture_optional(access, refresh)?
            .context("Claude external login or approval changed before refresh")
    }

    pub(in crate::auth) fn capture_optional(access: &str, refresh: &str) -> Result<Option<Self>> {
        let original = ClaudeCredentials {
            access_token: access.to_owned(),
            refresh_token: refresh.to_owned(),
            expires_at: 0,
            scopes: Vec::new(),
            subscription_type: None,
        };
        let mut captured = None;
        for source in sources() {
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
        Ok(captured)
    }

    pub(in crate::auth) fn saved_pin(&self) -> Option<&jcode_provider_core::AccountPin> {
        self.saved_pin.as_ref()
    }

    pub(in crate::auth) fn bind_saved(&self, pin: &jcode_provider_core::AccountPin) -> Result<()> {
        let home = crate::storage::jcode_dir()?;
        let _account_lock = crate::auth::account_store::lock_store(&home, "auth.json")?;
        let _overlay_lock = crate::auth::account_store::lock_store(&home, FILE)?;
        self.source.validate(&self.original)?;
        anyhow::ensure!(
            source_key(self.source, &self.original)? == self.key,
            "Claude source home changed"
        );
        anyhow::ensure!(
            self.saved_pin
                .as_ref()
                .is_some_and(|saved| saved.record_id == pin.record_id),
            "Claude external saved record changed"
        );
        let current = crate::auth::account_pins::load_claude(pin)?.0;
        anyhow::ensure!(
            list_accounts()?
                .iter()
                .filter(|account| account.refresh == current.refresh_token)
                .count()
                == 1,
            "Claude external saved grant is ambiguous"
        );
        let (label, expected) = capture_refresh_pin(pin, &current.refresh_token)?;
        let mut stored = rotations()?;
        let mut successor = self.original.clone();
        if current.refresh_token == self.original.refresh_token {
            follow_grant(&mut successor, &stored)?;
        }
        let initial = if successor.refresh_token != self.original.refresh_token {
            &successor
        } else {
            &current
        };
        let mut recovery_tokens = match stored.get(&self.key) {
            Some(entry) => ClaudeCredentials {
                access_token: entry.tokens.access_token.clone(),
                refresh_token: entry.tokens.refresh_token.clone(),
                expires_at: entry.tokens.expires_at,
                scopes: entry.tokens.scopes.clone(),
                subscription_type: None,
            },
            None => initial.clone(),
        };
        follow_grant(&mut recovery_tokens, &stored)?;
        let entry = stored.entry(self.key.clone()).or_insert_with(|| Rotation {
            tokens: OAuthTokens {
                access_token: initial.access_token.clone(),
                refresh_token: initial.refresh_token.clone(),
                expires_at: initial.expires_at,
                id_token: None,
                scopes: initial.scopes.clone(),
            },
            saved_pin: None,
        });
        let recovery = (current.refresh_token == self.original.refresh_token
            && recovery_tokens.refresh_token != current.refresh_token)
            .then_some(OAuthTokens {
                access_token: recovery_tokens.access_token,
                refresh_token: recovery_tokens.refresh_token,
                expires_at: recovery_tokens.expires_at,
                id_token: None,
                scopes: recovery_tokens.scopes,
            });
        if let Some(saved) = &entry.saved_pin {
            anyhow::ensure!(
                saved.record_id == pin.record_id,
                "Claude external saved record was replaced"
            );
        } else {
            entry.saved_pin = Some(pin.clone());
            // Persist the UUID before redeeming a grant; later rotations only publish auth.json.
            crate::storage::write_json_secret(&path()?, &stored)?;
        }
        if let Some(tokens) = recovery {
            commit_captured_refresh(&label, Some(&expected), &current.refresh_token, &tokens)?;
        }
        Ok(())
    }

    pub(in crate::auth) fn is_original_generation(&self, current: &ClaudeCredentials) -> bool {
        current.access_token == self.original.access_token
            && current.refresh_token == self.original.refresh_token
    }

    pub(in crate::auth) fn flight_key(&self, refresh_token: &str) -> Result<String> {
        anyhow::ensure!(
            source_key(self.source, &self.original)? == self.key,
            "Claude source home changed"
        );
        grant_flight_key(refresh_token)
    }

    pub(in crate::auth) fn admit(&self) -> Result<(ClaudeCredentials, Self)> {
        self.reload()?;
        let (credentials, source) = if self.saved_pin.is_some() {
            (self.reload()?, self.clone())
        } else {
            let (credentials, ClaudeRefreshSource::External(source)) =
                resolve(self.source, self.original.clone())?
            else {
                anyhow::bail!("Claude external refresh source changed")
            };
            (credentials, source)
        };
        if let Some(pin) = source.saved_pin() {
            source.bind_saved(pin)?;
            return Ok((source.reload()?, source));
        }
        Ok((credentials, source))
    }

    pub(in crate::auth) fn preflight_binding(&self) -> Result<()> {
        self.reload()?;
        let home = crate::storage::jcode_dir()?;
        let _account = crate::auth::account_store::lock_store(&home, "auth.json")?;
        let _overlay = crate::auth::account_store::lock_store(&home, FILE)?;
        crate::storage::write_json_secret(&path()?, &rotations()?)
    }

    pub(in crate::auth) fn publish_account_admission(
        &self,
        account: &AnthropicAccount,
        auth: &JcodeAuthFile,
        admitted_refresh: &str,
    ) -> Result<()> {
        let home = crate::storage::jcode_dir()?;
        let _account = crate::auth::account_store::lock_store(&home, "auth.json")?;
        let _overlay = crate::auth::account_store::lock_store(&home, FILE)?;
        self.source.validate(&self.original)?;
        anyhow::ensure!(
            source_key(self.source, &self.original)? == self.key,
            "Claude source home changed"
        );
        let pin = jcode_provider_core::AccountPin {
            label: account.label.clone(),
            identity: crate::auth::account_pins::claude_identity(account),
            record_id: account.record_id.clone(),
        };
        anyhow::ensure!(
            pin.record_id.is_some(),
            "Claude admission requires a record UUID"
        );
        if let Some(original) = &self.saved_pin {
            anyhow::ensure!(
                original.record_id == pin.record_id,
                "Claude admission record was replaced"
            );
        }
        let previous = rotations()?;
        let mut next = previous.clone();
        for source in std::iter::once(self.source).chain(sources()) {
            let mut seen = BTreeSet::new();
            while let Ok(original) = source.credentials_matching(|original| {
                source_key(source, original).is_ok_and(|key| !seen.contains(&key))
                    && (original.refresh_token == self.original.refresh_token || {
                        let mut current = original.clone();
                        follow_grant(&mut current, &previous).is_ok()
                            && current.refresh_token == admitted_refresh
                    })
            }) {
                let key = source_key(source, &original)?;
                seen.insert(key.clone());
                source.validate(&original)?;
                if let Some(saved) = next.get(&key).and_then(|entry| entry.saved_pin.as_ref()) {
                    anyhow::ensure!(
                        saved.record_id == pin.record_id,
                        "Claude admitted source record was replaced"
                    );
                }
                next.insert(
                    key,
                    Rotation {
                        tokens: OAuthTokens {
                            access_token: original.access_token,
                            refresh_token: original.refresh_token,
                            expires_at: original.expires_at,
                            id_token: None,
                            scopes: original.scopes,
                        },
                        saved_pin: Some(pin.clone()),
                    },
                );
            }
        }
        // Register original witnesses before publishing the one authoritative token record.
        crate::storage::write_json_secret(&path()?, &next)?;
        if let Err(error) = save_auth_file(auth) {
            crate::storage::write_json_secret(&path()?, &previous)
                .context("Could not restore Claude source bindings after failed admission")?;
            return Err(error);
        }
        Ok(())
    }

    pub(in crate::auth) fn reload(&self) -> Result<ClaudeCredentials> {
        self.source.validate(&self.original).map_err(|_| {
            anyhow::anyhow!("Claude external login or approval changed; refresh was not saved")
        })?;
        anyhow::ensure!(
            source_key(self.source, &self.original)? == self.key,
            "Claude source home changed"
        );
        if let Some(pin) = &self.saved_pin {
            return Ok(crate::auth::account_pins::load_claude(pin)?.0);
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
        anyhow::ensure!(
            self.saved_pin.is_none(),
            "Saved Claude rotations must use their captured record"
        );
        anyhow::ensure!(
            !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
            "Claude external refresh returned empty credentials"
        );
        let mut stored = rotations()?;
        if let Some(entry) = stored.get(&self.key)
            && let Some(pin) = &entry.saved_pin
        {
            let mut admitted = ClaudeCredentials {
                access_token: entry.tokens.access_token.clone(),
                refresh_token: entry.tokens.refresh_token.clone(),
                expires_at: entry.tokens.expires_at,
                scopes: entry.tokens.scopes.clone(),
                subscription_type: None,
            };
            follow_grant(&mut admitted, &stored)?;
            anyhow::ensure!(
                admitted.access_token == expected.access_token
                    && admitted.refresh_token == expected.refresh_token,
                "Claude admission grant changed during refresh"
            );
            let (label, captured) = capture_refresh_pin(pin, &expected.refresh_token)?;
            commit_captured_refresh(&label, Some(&captured), &expected.refresh_token, tokens)?;
            return Ok(());
        }
        anyhow::ensure!(
            current.access_token == expected.access_token
                && current.refresh_token == expected.refresh_token,
            "Claude external refresh was superseded; refreshed tokens were not saved"
        );
        stored.insert(
            grant_key(&expected.refresh_token)?,
            Rotation {
                tokens: tokens.clone(),
                saved_pin: None,
            },
        );
        crate::storage::write_json_secret(&path()?, &stored)?;
        Ok(())
    }

    pub(in crate::auth) fn commit_registered_admission(
        &self,
        label: &str,
        expected: &ClaudeCredentials,
        tokens: &OAuthTokens,
    ) -> Result<bool> {
        let home = crate::storage::jcode_dir()?;
        let _account = crate::auth::account_store::lock_store(&home, "auth.json")?;
        let _overlay = crate::auth::account_store::lock_store(&home, FILE)?;
        let Some(pin) = rotations()?
            .get(&self.key)
            .and_then(|entry| entry.saved_pin.clone())
        else {
            return Ok(false);
        };
        if let Some(claimed) = load_auth_file()?
            .anthropic_accounts
            .iter()
            .find(|account| account.label == label)
        {
            anyhow::ensure!(
                claimed.record_id == pin.record_id,
                "Claude validation destination was claimed by another login"
            );
        }
        self.commit(expected, tokens)?;
        Ok(true)
    }
}

fn grant_key(refresh_token: &str) -> Result<String> {
    anyhow::ensure!(
        !refresh_token.is_empty(),
        "No refresh token available for approved Claude source"
    );
    let home = std::fs::canonicalize(crate::storage::jcode_dir()?)?;
    Ok(format!(
        "claude-grant:{}",
        fingerprint(&[
            home.as_os_str().as_encoded_bytes(),
            b"claude",
            refresh_token.as_bytes(),
        ])
    ))
}

pub(in crate::auth) fn grant_flight_key(refresh_token: &str) -> Result<String> {
    Ok(format!("claude-external:{}", grant_key(refresh_token)?))
}

fn follow_grant(
    credentials: &mut ClaudeCredentials,
    stored: &BTreeMap<String, Rotation>,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    loop {
        let key = grant_key(&credentials.refresh_token)?;
        let Some(entry) = stored.get(&key) else {
            return Ok(());
        };
        anyhow::ensure!(
            seen.insert(key),
            "Claude external grant lineage contains a cycle"
        );
        anyhow::ensure!(
            entry.saved_pin.is_none()
                && !entry.tokens.access_token.is_empty()
                && !entry.tokens.refresh_token.is_empty(),
            "Stored external Claude grant rotation is invalid"
        );
        let same_grant = credentials.refresh_token == entry.tokens.refresh_token;
        credentials.access_token = entry.tokens.access_token.clone();
        credentials.refresh_token = entry.tokens.refresh_token.clone();
        credentials.expires_at = entry.tokens.expires_at;
        if !entry.tokens.scopes.is_empty() {
            credentials.scopes = entry.tokens.scopes.clone();
        }
        if same_grant {
            return Ok(());
        }
    }
}

fn migrate_grant(
    current_source: Source,
    refresh: &str,
    stored: &mut BTreeMap<String, Rotation>,
) -> Result<()> {
    let key = grant_key(refresh)?;
    if stored.contains_key(&key)
        || !stored
            .iter()
            .any(|(key, entry)| !key.starts_with("claude-grant:") && entry.saved_pin.is_none())
    {
        return Ok(());
    }
    let mut successor: Option<OAuthTokens> = None;
    for source in std::iter::once(current_source).chain(sources()) {
        let mut seen = BTreeSet::new();
        while let Ok(original) = source.credentials_matching(|original| {
            original.refresh_token == refresh
                && source_key(source, original).is_ok_and(|key| {
                    !seen.contains(&key)
                        && stored
                            .get(&key)
                            .is_some_and(|entry| entry.saved_pin.is_none())
                })
        }) {
            let proof_key = source_key(source, &original)?;
            seen.insert(proof_key.clone());
            let tokens = &stored
                .get(&proof_key)
                .context("Claude legacy proof disappeared")?
                .tokens;
            if let Some(previous) = &successor {
                anyhow::ensure!(
                    previous.access_token == tokens.access_token
                        && previous.refresh_token == tokens.refresh_token,
                    "Claude legacy rotations conflict; sign in again"
                );
            }
            source.validate(&original)?;
            successor = Some(tokens.clone());
        }
    }
    if let Some(tokens) = successor {
        anyhow::ensure!(
            !tokens.access_token.is_empty() && !tokens.refresh_token.is_empty(),
            "Stored external Claude rotation is invalid"
        );
        stored.insert(
            key,
            Rotation {
                tokens,
                saved_pin: None,
            },
        );
        crate::storage::write_json_secret(&path()?, stored)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "claude_grant_store_tests.rs"]
mod grant_store_tests;

fn source_key(source: Source, credentials: &ClaudeCredentials) -> Result<String> {
    Ok(fingerprint(&[
        path()?.as_os_str().as_encoded_bytes(),
        source.id().as_bytes(),
        source.path()?.as_os_str().as_encoded_bytes(),
        credentials.access_token.as_bytes(),
        credentials.refresh_token.as_bytes(),
    ]))
}

fn token_matches(credentials: &ClaudeCredentials, access: &str, refresh: &str) -> bool {
    (!access.is_empty() && access == credentials.access_token)
        || (!refresh.is_empty() && refresh == credentials.refresh_token)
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
            .filter(|source| *source != ExternalAuthSource::OpenCode)
            .map(Source::Other),
    )
}

pub(in crate::auth) fn prepare_saved_refresh(pin: &jcode_provider_core::AccountPin) -> Result<()> {
    let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let credentials = crate::auth::account_pins::load_claude(pin)?.0;
    let stored = rotations()?;
    let mut proofs = Vec::new();
    for source in sources() {
        let mut bound = BTreeSet::new();
        while let Ok(original) = source.credentials_matching(|original| {
            source_key(source, original).is_ok_and(|key| {
                !bound.contains(&key)
                    && match stored.get(&key).and_then(|entry| entry.saved_pin.as_ref()) {
                        Some(saved) => saved.record_id == pin.record_id,
                        None => token_matches(
                            original,
                            &credentials.access_token,
                            &credentials.refresh_token,
                        ),
                    }
            })
        }) {
            bound.insert(source_key(source, &original)?);
            let (_, ClaudeRefreshSource::External(proof)) = resolve(source, original)? else {
                anyhow::bail!("Claude external refresh source changed")
            };
            proofs.push(proof);
        }
    }
    for proof in proofs {
        proof.bind_saved(pin)?;
    }
    Ok(())
}
