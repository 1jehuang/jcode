//! Private source-to-grant links committed atomically with saved Claude tokens.
use super::*;
use std::collections::BTreeMap;

const FIELD: &str = "grant_lineage";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lineage {
    home: String,
    pub(super) links: BTreeMap<String, Option<Binding>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    refresh: String,
    flight: String,
    email: Option<String>,
}

pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Lineage>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let result: Option<Lineage> = serde_json::from_value(value)
        .map_err(|_| serde::de::Error::custom("Invalid private Claude grant lineage"))?;
    let hash = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if let Some(lineage) = &result
        && (!hash(&lineage.home)
            || lineage.links.iter().any(|(key, value)| {
                !hash(key)
                    || value.as_ref().is_some_and(|b| {
                        !hash(&b.refresh)
                            || !hash(&b.flight)
                            || b.email.as_deref().is_some_and(|e| !hash(e))
                    })
            }))
    {
        return Err(serde::de::Error::custom(
            "Invalid private Claude grant lineage",
        ));
    }
    Ok(result)
}

fn home_key(home: &std::path::Path) -> Result<String> {
    Ok(external_refresh::fingerprint(&[std::fs::canonicalize(
        home,
    )?
    .as_os_str()
    .as_encoded_bytes()]))
}

pub(super) fn localize(auth: &mut JcodeAuthFile, home: &std::path::Path) -> Result<()> {
    let home = home_key(home)?;
    if auth.grant_lineage.as_ref().is_some_and(|l| l.home != home) {
        auth.grant_lineage = None;
    }
    Ok(())
}

fn refresh_key(refresh: &str) -> String {
    external_refresh::fingerprint(&[refresh.as_bytes()])
}

fn email_key(account: &AnthropicAccount) -> Option<String> {
    refresh_cas::known_email(account)
        .map(|email| external_refresh::fingerprint(&[email.as_bytes()]))
}

fn matches_binding(binding: &Binding, account: &AnthropicAccount) -> bool {
    !account.refresh.is_empty()
        && refresh_key(&account.refresh) == binding.refresh
        && !binding
            .email
            .as_ref()
            .zip(email_key(account).as_ref())
            .is_some_and(|(a, b)| a != b)
}

pub(super) fn reconcile(auth: &mut JcodeAuthFile) {
    if let Some(lineage) = &mut auth.grant_lineage {
        for value in lineage.links.values_mut() {
            if let Some(binding) = value {
                let mut accounts = auth
                    .anthropic_accounts
                    .iter()
                    .filter(|a| matches_binding(binding, a));
                let first = accounts.next();
                if first.is_none() || accounts.next().is_some() {
                    *value = None;
                } else if binding.email.is_none() {
                    binding.email = first.and_then(email_key);
                }
            }
        }
    }
}

fn saved_source_key(
    auth: &JcodeAuthFile,
    home: &std::path::Path,
    access: &str,
    refresh: &str,
) -> String {
    let mut key = external_refresh::fingerprint(&[
        home.join("auth.json").as_os_str().as_encoded_bytes(),
        b"claude-saved",
        access.as_bytes(),
        refresh.as_bytes(),
    ]);
    // A new explicit save cannot revive a proof captured before its tombstone.
    while matches!(
        auth.grant_lineage.as_ref().and_then(|l| l.links.get(&key)),
        Some(None)
    ) {
        key = external_refresh::fingerprint(&[b"revoked", key.as_bytes()]);
    }
    key
}

pub(super) fn invalidate(
    auth: &mut JcodeAuthFile,
    access: &str,
    refresh: &str,
    home: &std::path::Path,
) -> Result<()> {
    if refresh.is_empty() {
        return Ok(());
    }
    let source = saved_source_key(auth, home, access, refresh);
    let lineage = auth.grant_lineage.get_or_insert(Lineage {
        home: home_key(home)?,
        links: BTreeMap::new(),
    });
    let key = refresh_key(refresh);
    for value in lineage.links.values_mut() {
        if value.as_ref().is_some_and(|b| b.refresh == key) {
            *value = None;
        }
    }
    lineage.links.insert(source, None);
    Ok(())
}

pub(super) fn advance(auth: &mut JcodeAuthFile, old: &str, new: &str) {
    if let Some(lineage) = &mut auth.grant_lineage {
        let old = refresh_key(old);
        for binding in lineage.links.values_mut().flatten() {
            if binding.refresh == old {
                binding.refresh = refresh_key(new);
            }
        }
    }
}

pub(super) fn credentials(account: &AnthropicAccount) -> ClaudeCredentials {
    ClaudeCredentials {
        access_token: account.access.clone(),
        refresh_token: account.refresh.clone(),
        expires_at: account.expires,
        scopes: account.scopes.clone(),
        subscription_type: account.subscription_type.clone(),
    }
}

fn unique<'a>(
    accounts: impl Iterator<Item = &'a AnthropicAccount>,
) -> Result<Option<AnthropicAccount>> {
    let mut accounts = accounts;
    let first = accounts.next().cloned();
    anyhow::ensure!(
        accounts.next().is_none(),
        "Claude shared grant is ambiguous"
    );
    Ok(first)
}

pub(super) fn source_account(
    auth: &JcodeAuthFile,
    key: &str,
    original: &ClaudeCredentials,
    selected: &ClaudeCredentials,
) -> Result<Option<AnthropicAccount>> {
    if let Some(value) = auth.grant_lineage.as_ref().and_then(|l| l.links.get(key)) {
        let binding = value
            .as_ref()
            .context("Claude source grant was replaced or removed")?;
        return Ok(Some(
            unique(
                auth.anthropic_accounts
                    .iter()
                    .filter(|a| matches_binding(binding, a)),
            )?
            .context("Claude source grant was replaced or removed")?,
        ));
    }
    let holds = |creds: &ClaudeCredentials, a: &AnthropicAccount| {
        (!a.access.is_empty() && a.access == creds.access_token)
            || (!a.refresh.is_empty() && a.refresh == creds.refresh_token)
    };
    unique(
        auth.anthropic_accounts
            .iter()
            .filter(|a| holds(original, a) || holds(selected, a)),
    )
}

pub(super) fn source_flight(key: &str) -> Result<Option<String>> {
    let auth = load_auth_file()?;
    auth.grant_lineage
        .as_ref()
        .and_then(|l| l.links.get(key))
        .map(|value| {
            value
                .as_ref()
                .map(|b| b.flight.clone())
                .context("Claude source grant was replaced or removed")
        })
        .transpose()
}

#[derive(Clone)]
pub struct SavedRefresh {
    pub(super) expected: AnthropicAccount,
    pub(in crate::auth) flight: String,
    links: Vec<String>,
    pending: Option<String>,
    home: String,
}

impl SavedRefresh {
    pub(super) fn has_links(&self) -> bool {
        self.links.len() > usize::from(self.pending.is_some())
    }

    pub(super) fn reload_source(
        &self,
        key: &str,
        original: &ClaudeCredentials,
    ) -> Result<AnthropicAccount> {
        let auth = load_auth_file()?;
        if self.has_links()
            || self.pending.as_ref().is_some_and(|key| {
                auth.grant_lineage
                    .as_ref()
                    .is_some_and(|l| l.links.contains_key(key))
            })
        {
            return self.reload();
        }
        let account = source_account(&auth, key, original, &credentials(&self.expected))?
            .context("Claude source grant changed")?;
        anyhow::ensure!(
            !refresh_cas::conflicting_email(&account, &self.expected),
            "Claude source grant changed"
        );
        Ok(account)
    }
    pub(super) fn capture(auth: &JcodeAuthFile, expected: AnthropicAccount) -> Result<Self> {
        let home = crate::storage::jcode_dir()?;
        anyhow::ensure!(
            !expected.refresh.is_empty(),
            "No saved Claude refresh token"
        );
        let mut links = Vec::new();
        let mut flight = None;
        if let Some(lineage) = &auth.grant_lineage {
            for (key, binding) in &lineage.links {
                if let Some(binding) = binding
                    && matches_binding(binding, &expected)
                {
                    anyhow::ensure!(
                        flight.as_ref().is_none_or(|f| f == &binding.flight),
                        "Claude shared grant flights are ambiguous"
                    );
                    flight = Some(binding.flight.clone());
                    links.push(key.clone());
                }
            }
        }
        let flight = match flight {
            Some(f) => f,
            None => external_refresh::grant_key(&expected.refresh)?,
        };
        let key = saved_source_key(auth, &home, &expected.access, &expected.refresh);
        let pending = (!links.contains(&key)).then(|| key.clone());
        if pending.is_some() {
            links.push(key);
        }
        Ok(Self {
            expected,
            flight,
            links,
            pending,
            home: home_key(&home)?,
        })
    }

    pub(super) fn capture_source(
        auth: &JcodeAuthFile,
        expected: AnthropicAccount,
        key: &str,
        original: &ClaudeCredentials,
    ) -> Result<Self> {
        match Self::capture(auth, expected.clone()) {
            Ok(saved) => Ok(saved),
            Err(error) => {
                let home = crate::storage::jcode_dir()?;
                let own = saved_source_key(auth, &home, &expected.access, &expected.refresh);
                let links = auth.grant_lineage.as_ref().map(|l| &l.links);
                let alias = links.and_then(|l| l.get(key)).and_then(Option::as_ref);
                let anchor = links.and_then(|l| l.get(&own)).and_then(Option::as_ref);
                // Recover only the old first-binding split, anchored by the exact saved pair.
                let recoverable = match (alias, anchor) {
                    (Some(alias), Some(anchor)) => {
                        !original.access_token.is_empty()
                            && original.access_token == expected.access
                            && !original.refresh_token.is_empty()
                            && original.refresh_token != expected.refresh
                            && matches_binding(alias, &expected)
                            && matches_binding(anchor, &expected)
                            && anchor.flight == external_refresh::grant_key(&expected.refresh)?
                            && alias.flight == external_refresh::grant_key(&original.refresh_token)?
                    }
                    _ => false,
                };
                if !recoverable {
                    return Err(error);
                }
                let mut coherent = auth.clone();
                coherent
                    .grant_lineage
                    .as_mut()
                    .context("Claude source grant changed")?
                    .links
                    .remove(key);
                Self::capture(&coherent, expected)
            }
        }
    }

    pub(in crate::auth) fn reload(&self) -> Result<AnthropicAccount> {
        anyhow::ensure!(
            self.home == home_key(&crate::storage::jcode_dir()?)?,
            "Claude saved source home changed"
        );
        let auth = load_auth_file()?;
        let mut target = None;
        for key in &self.links {
            let binding = auth.grant_lineage.as_ref().and_then(|l| l.links.get(key));
            if binding.is_none() && self.pending.as_ref() == Some(key) {
                continue;
            }
            let binding = binding
                .and_then(Option::as_ref)
                .context("Claude source grant was replaced or removed")?;
            anyhow::ensure!(binding.flight == self.flight, "Claude source grant changed");
            anyhow::ensure!(
                target.as_ref().is_none_or(|t| t == &binding.refresh),
                "Claude shared grant is ambiguous"
            );
            target = Some(binding.refresh.clone());
        }
        let target = target.unwrap_or_else(|| refresh_key(&self.expected.refresh));
        unique(auth.anthropic_accounts.iter().filter(|a| {
            !a.refresh.is_empty()
                && refresh_key(&a.refresh) == target
                && !refresh_cas::conflicting_email(a, &self.expected)
                && self.links.iter().all(|key| {
                    auth.grant_lineage
                        .as_ref()
                        .and_then(|l| l.links.get(key))
                        .and_then(Option::as_ref)
                        .is_none_or(|binding| matches_binding(binding, a))
                })
        }))?
        .context("Claude saved grant changed")
    }

    pub(in crate::auth) fn preflight(&self) -> Result<AnthropicAccount> {
        let _lock =
            crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
        let current = self.reload()?;
        external_refresh::prepare_matching_sources(&current)?;
        let current = self.reload()?;
        let mut auth = load_auth_file()?;
        self.initialize_pending(&mut auth, &current, &crate::storage::jcode_dir()?)?;
        write_auth_file(&auth)?;
        Ok(current)
    }

    fn initialize_pending(
        &self,
        auth: &mut JcodeAuthFile,
        current: &AnthropicAccount,
        home: &std::path::Path,
    ) -> Result<()> {
        if let Some(key) = &self.pending {
            auth.grant_lineage
                .get_or_insert(Lineage {
                    home: home_key(home)?,
                    links: BTreeMap::new(),
                })
                .links
                .entry(key.clone())
                .or_insert_with(|| {
                    Some(Binding {
                        refresh: refresh_key(&current.refresh),
                        flight: self.flight.clone(),
                        email: email_key(current),
                    })
                });
        }
        Ok(())
    }

    pub(in crate::auth) fn commit(
        &self,
        expected: &AnthropicAccount,
        tokens: &crate::auth::oauth::OAuthTokens,
        source: Option<&ExternalClaudeRefreshSource>,
    ) -> Result<()> {
        let _lock =
            crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
        self.reload()?;
        if let Some(source) = source {
            source.reload()?;
        }
        commit_captured_refresh(&expected.label, Some(expected), &expected.refresh, tokens)
    }
}

pub(super) fn bind_source(
    key: &str,
    original: &ClaudeCredentials,
    selected: &ClaudeCredentials,
    successor: Option<(&ClaudeCredentials, &crate::auth::oauth::OAuthTokens)>,
) -> Result<SavedRefresh> {
    let home = crate::storage::jcode_dir()?;
    let _lock = crate::auth::account_store::lock_store(&home, "auth.json")?;
    let mut auth = load_auth_file()?;
    let account =
        source_account(&auth, key, original, selected)?.context("Claude saved grant changed")?;
    let prior = SavedRefresh::capture_source(&auth, account.clone(), key, original)?;
    prior.initialize_pending(&mut auth, &account, &home)?;
    let lineage = auth.grant_lineage.get_or_insert(Lineage {
        home: home_key(&home)?,
        links: BTreeMap::new(),
    });
    let binding = lineage.links.entry(key.into()).or_insert_with(|| {
        Some(Binding {
            refresh: refresh_key(&account.refresh),
            flight: prior.flight.clone(),
            email: email_key(&account),
        })
    });
    binding
        .as_mut()
        .context("Claude source grant was replaced or removed")?
        .flight = prior.flight;
    // Older versions may have published a proven successor only in the private overlay.
    let recovered = if let Some((expected, tokens)) = successor {
        anyhow::ensure!(
            account.refresh == expected.refresh_token,
            "Claude saved grant changed during external refresh"
        );
        Some(refresh_cas::apply_refresh_account(
            &mut auth, &account, tokens,
        )?)
    } else if account.refresh == original.refresh_token
        && selected.refresh_token != original.refresh_token
    {
        let tokens = crate::auth::oauth::OAuthTokens {
            access_token: selected.access_token.clone(),
            refresh_token: selected.refresh_token.clone(),
            expires_at: selected.expires_at,
            id_token: None,
            scopes: selected.scopes.clone(),
        };
        Some(refresh_cas::apply_refresh_account(
            &mut auth, &account, &tokens,
        )?)
    } else {
        None
    };
    let account =
        source_account(&auth, key, original, selected)?.context("Claude saved grant changed")?;
    let saved = SavedRefresh::capture(&auth, account.clone())?;
    write_auth_file(&auth)?;
    if let Some((label, previous)) = recovered {
        crate::usage::carry_anthropic_usage_across_token_refresh(&previous, &account.access);
        crate::usage::invalidate_anthropic_usage_auth_failure(&label);
    }
    Ok(saved)
}

pub(in crate::auth) fn prepare_saved_refresh(label: &str) -> Result<SavedRefresh> {
    let _lock = crate::auth::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let account = load_auth_file()?
        .anthropic_accounts
        .into_iter()
        .find(|a| a.label == label)
        .context("Claude saved account is unavailable")?;
    capture_refresh_account(label, &account.refresh)?;
    external_refresh::prepare_matching_sources(&account)?;
    let auth = load_auth_file()?;
    let current = auth
        .anthropic_accounts
        .iter()
        .find(|a| a.label == label)
        .cloned()
        .context("Claude saved grant changed")?;
    SavedRefresh::capture(&auth, current)
}

pub(in crate::auth) fn transfer_lineage(
    home: &std::path::Path,
    store: &mut serde_json::Value,
    previous: &serde_json::Value,
    new: &str,
    verified: bool,
) -> Result<()> {
    let old_access = previous["access"]
        .as_str()
        .context("Invalid previous Claude access")?;
    let old = previous["refresh"]
        .as_str()
        .context("Invalid previous Claude refresh")?;
    let mut auth: JcodeAuthFile = serde_json::from_value(store.clone())
        .map_err(|_| anyhow::anyhow!("Invalid private Claude grant lineage"))?;
    localize(&mut auth, home)?;
    if verified {
        let key = saved_source_key(&auth, home, old_access, old);
        let mut flights = auth
            .grant_lineage
            .as_ref()
            .into_iter()
            .flat_map(|l| l.links.values().flatten())
            .filter(|b| b.refresh == refresh_key(old))
            .map(|b| &b.flight);
        let first = flights.next().cloned();
        anyhow::ensure!(
            flights.all(|f| Some(f) == first.as_ref()),
            "Claude shared grant flights are ambiguous"
        );
        let flight = match first {
            Some(flight) => flight,
            None => external_refresh::grant_key_at(home, old)?,
        };
        let email = previous["email"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| external_refresh::fingerprint(&[s.to_ascii_lowercase().as_bytes()]))
            .or_else(|| {
                auth.anthropic_accounts
                    .iter()
                    .find(|a| a.refresh == new)
                    .and_then(email_key)
            });
        auth.grant_lineage
            .get_or_insert(Lineage {
                home: home_key(home)?,
                links: BTreeMap::new(),
            })
            .links
            .entry(key)
            .or_insert(Some(Binding {
                refresh: refresh_key(old),
                flight,
                email,
            }));
        advance(&mut auth, old, new);
    } else {
        invalidate(&mut auth, old_access, old, home)?;
    }
    reconcile(&mut auth);
    store
        .as_object_mut()
        .context("Invalid Claude store")?
        .remove(FIELD);
    if let Some(lineage) = auth.grant_lineage {
        store[FIELD] = serde_json::to_value(lineage)?;
    }
    Ok(())
}

pub(super) fn captured_account_source(
    auth: &JcodeAuthFile,
    account: &AnthropicAccount,
) -> Result<ClaudeRefreshSource> {
    if account.refresh.is_empty() {
        return Ok(ClaudeRefreshSource::Account(account.label.clone()));
    }
    Ok(ClaudeRefreshSource::Saved(SavedRefresh::capture(
        auth,
        account.clone(),
    )?))
}

pub(crate) fn list_accounts_with_refresh_sources()
-> Result<Vec<(AnthropicAccount, ClaudeRefreshSource)>> {
    let auth = load_auth_file()?;
    auth.anthropic_accounts
        .iter()
        .map(|account| Ok((account.clone(), captured_account_source(&auth, account)?)))
        .collect()
}
