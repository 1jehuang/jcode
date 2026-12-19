//! Bind an individual response to the credential that sent it. Direct
//! background HTTP calls and streamed chat share the same ledger boundary.
use crate::{
    auth,
    auth::codex::{CodexCredentials, OpenAiAccount},
    message::CacheWriteTtls,
    provider::pricing::UsagePricing,
};

// Match the actual request credential, not the mutable active-account setting.
// Prefer token identity over account_id because multiple logins may share an ID.
fn credential_label(creds: &CodexCredentials, accounts: &[OpenAiAccount]) -> Option<String> {
    let mut exact = accounts.iter().filter(|account| {
        (!creds.refresh_token.is_empty() && account.refresh_token == creds.refresh_token)
            || (!creds.access_token.is_empty() && account.access_token == creds.access_token)
    });
    if let Some(account) = exact.next() {
        return exact.next().is_none().then(|| account.label.clone());
    }
    let mut matches = accounts
        .iter()
        .filter(|account| creds.account_id.is_some() && account.account_id == creds.account_id);
    if let Some(account) = matches.next() {
        return matches.next().is_none().then(|| account.label.clone());
    }
    // Legacy credentials outside the labeled account store belong to default.
    accounts.is_empty().then(|| "default".to_string())
}

fn matching_label(token: &str, accounts: &[auth::claude::AnthropicAccount]) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    let mut matches = accounts.iter().filter(|account| account.access == token);
    if let Some(account) = matches.next() {
        return matches.next().is_none().then(|| account.label.clone());
    }
    // Legacy credentials without named accounts are exposed as the default login.
    accounts.is_empty().then(|| "default".to_string())
}

pub fn anthropic_credential_label(is_oauth: bool, token: &str) -> Option<String> {
    if !is_oauth {
        return None;
    }
    let label = match auth::claude::list_accounts() {
        Ok(accounts) => matching_label(token, &accounts),
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot load Anthropic accounts for usage attribution: {error}"
            ));
            return None;
        }
    };
    if label.is_none() {
        crate::logging::warn(
            "Anthropic usage not recorded: request credential could not be attributed to a unique account",
        );
    }
    label
}

/// Never fall back to charging an API key for an unattributable OAuth response.
#[derive(Clone, Debug)]
pub enum UsageDestination {
    ChatGpt(String),
    Claude(String),
    ApiKey(String),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ResponseUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub read: Option<u64>,
    pub write: Option<u64>,
    pub ttls: Option<CacheWriteTtls>,
}

impl UsageDestination {
    pub fn openai(creds: &CodexCredentials) -> Option<Self> {
        if creds.refresh_token.is_empty() && creds.id_token.is_none() {
            return Some(Self::ApiKey("openai:api-key".into()));
        }
        let label = auth::codex::list_accounts()
            .ok()
            .and_then(|accounts| credential_label(creds, &accounts));
        if label.is_none() {
            crate::logging::warn("ChatGPT usage not recorded: ambiguous request credential");
        }
        label.map(Self::ChatGpt)
    }

    pub fn anthropic(is_oauth: bool, label: Option<&str>) -> Option<Self> {
        if is_oauth {
            label.map(|s| Self::Claude(s.to_owned()))
        } else {
            Some(Self::ApiKey("claude:api-key".into()))
        }
    }

    /// Consume the destination once. Wait for durability before delivering
    /// terminal usage, with blocking disk IO off the async executor.
    pub async fn record(self, model: &str, tier: Option<&str>, usage: ResponseUsage) {
        let ResponseUsage {
            input,
            output,
            read,
            write,
            ttls,
        } = usage;
        if [input, output, read, write].iter().all(Option::is_none) {
            return;
        }
        let model = model.to_owned();
        let tier = tier.map(str::to_owned);
        if let Err(error) = tokio::task::spawn_blocking(move || match self {
            Self::ChatGpt(label) => super::record_openai_oauth_usage_with_writes(
                &label,
                &model,
                tier.as_deref(),
                input,
                output,
                read,
                write,
            ),
            Self::Claude(label) => super::record_anthropic_oauth_usage(
                &label,
                &model,
                input,
                output,
                read,
                write,
                tier.as_deref(),
                ttls.map(|t| t.five_minutes),
                ttls.map(|t| t.one_hour),
            ),
            Self::ApiKey(key) => {
                let amount = input.zip(output).and_then(|(i, o)| {
                    UsagePricing::resolve(&key, &model, tier.as_deref())?.cost_for_report(
                        i,
                        o,
                        read.unwrap_or(0),
                        write.unwrap_or(0),
                        ttls,
                    )
                });
                match amount {
                    Some(usd) => super::record_spend(&key, usd),
                    None => super::record_unpriced_spend(&key),
                }
            }
        })
        .await
        {
            crate::logging::warn(&format!("Provider usage recorder task failed: {error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(access: &str, refresh: &str) -> CodexCredentials {
        CodexCredentials {
            access_token: access.into(),
            refresh_token: refresh.into(),
            id_token: None,
            account_id: Some("shared-id".into()),
            expires_at: None,
        }
    }
    fn openai_account(label: &str, credentials: &CodexCredentials) -> OpenAiAccount {
        OpenAiAccount {
            label: label.into(),
            access_token: credentials.access_token.clone(),
            refresh_token: credentials.refresh_token.clone(),
            id_token: None,
            account_id: credentials.account_id.clone(),
            expires_at: None,
            email: None,
        }
    }

    #[test]
    fn attribution_uses_request_identity_not_active_account() {
        let one = creds("access-one", "refresh-one");
        let two = creds("access-two", "refresh-two");
        let accounts = vec![openai_account("one", &one), openai_account("two", &two)];
        assert_eq!(credential_label(&one, &accounts).as_deref(), Some("one"));
        assert_eq!(credential_label(&two, &accounts).as_deref(), Some("two"));
        assert_eq!(
            credential_label(&creds("rotated", "rotated"), &accounts),
            None
        );
        assert_eq!(
            credential_label(&creds("rotated", "rotated"), &accounts[..1]).as_deref(),
            Some("one")
        );
    }

    fn account(label: &str, token: &str) -> auth::claude::AnthropicAccount {
        auth::claude::AnthropicAccount {
            label: label.into(),
            access: token.into(),
            refresh: String::new(),
            expires: i64::MAX,
            email: None,
            subscription_type: None,
            scopes: vec![],
        }
    }

    #[test]
    fn matches_request_credential_not_active_account() {
        let accounts = vec![account("personal", "a"), account("work", "b")];
        assert_eq!(matching_label("b", &accounts).as_deref(), Some("work"));
        assert_eq!(matching_label("unknown", &accounts), None);
        assert_eq!(matching_label("", &[]), None);
        assert_eq!(matching_label("legacy", &[]).as_deref(), Some("default"));
        assert_eq!(
            matching_label("a", &[account("one", "a"), account("two", "a")]),
            None
        );
        assert_eq!(anthropic_credential_label(false, "b"), None);
    }
}
