//! Bind an individual response to the credential that sent it. Direct
//! background HTTP calls and streamed chat share the same ledger boundary.
use crate::{
    auth,
    auth::codex::{CodexCredentials, OpenAiAccount},
    message::{CacheWriteTtls, StreamEvent},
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

impl ResponseUsage {
    pub fn has_counts(self) -> bool {
        [self.input, self.output, self.read, self.write]
            .iter()
            .any(Option::is_some)
    }
}

// Receipts use an integer to keep session/history arithmetic exact. Do not
// saturate out-of-range amounts or round a positive price down to a free call.
fn usd_nanos(usd: f64) -> Option<u64> {
    let nanos = (usd * 1_000_000_000.0).round();
    (usd == 0.0 || (1.0..u64::MAX as f64).contains(&nanos)).then_some(nanos as u64)
}

impl UsageDestination {
    pub fn openai(creds: &CodexCredentials) -> Option<Self> {
        if creds.refresh_token.is_empty() && creds.id_token.is_none() {
            return Some(Self::ApiKey("openai:api-key".into()));
        }
        let label = match auth::codex::list_accounts() {
            Ok(accounts) => credential_label(creds, &accounts),
            Err(error) => {
                crate::logging::warn(&format!(
                    "Cannot load ChatGPT accounts for usage attribution: {error}"
                ));
                return None;
            }
        };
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

    /// Consume once for an accepted completion or an actual usage report.
    /// Wait for the ledger write before publishing the same price to the
    /// local session. OAuth equivalents never become API-key receipts.
    pub async fn record(
        self,
        model: &str,
        tier: Option<&str>,
        usage: ResponseUsage,
    ) -> Option<StreamEvent> {
        let model = model.to_owned();
        let tier = tier.map(str::to_owned);
        let metered = matches!(self, Self::ApiKey(_));
        let task = tokio::task::spawn_blocking(move || {
            let ResponseUsage {
                input,
                output,
                read,
                write,
                ttls,
            } = usage;
            match self {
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
                    super::record_api_request(&key, amount);
                    return amount.and_then(usd_nanos);
                }
            }
            None
        });
        let amount = match task.await {
            Ok(amount) => amount,
            Err(error) => {
                crate::logging::warn(&format!("Provider usage recorder task failed: {error}"));
                None
            }
        };
        metered.then_some(StreamEvent::MeteredCost(amount))
    }
}

use jcode_provider_core::SimpleCompletionUsage;

/// Snapshot collector for streams that can report partial or repeated usage.
/// A retry starts a new instance, even if its assistant output is rolled back.
#[derive(Default)]
pub struct AttemptUsage {
    destination: Option<UsageDestination>,
    model: String,
    tier: Option<String>,
    upstream: Option<String>,
    usage: SimpleCompletionUsage,
    completed: bool,
}

impl AttemptUsage {
    pub fn new(destination: Option<UsageDestination>, model: &str, tier: Option<&str>) -> Self {
        Self {
            destination,
            model: model.to_owned(),
            tier: tier.map(str::to_owned),
            ..Self::default()
        }
    }

    pub fn observe(&mut self, event: &StreamEvent) {
        if self.destination.is_none() {
            return;
        }
        match event {
            StreamEvent::ResolvedModel { model } if !model.trim().is_empty() => {
                self.model.clone_from(model)
            }
            StreamEvent::ServiceTier { tier, .. } if !tier.trim().is_empty() && tier != "auto" => {
                self.tier = Some(tier.clone())
            }
            StreamEvent::UpstreamProvider { provider } if !provider.trim().is_empty() => {
                self.upstream = Some(provider.clone())
            }
            StreamEvent::TokenUsage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } => {
                self.usage.observe_cumulative(
                    *input_tokens,
                    *output_tokens,
                    *cache_read_input_tokens,
                    *cache_creation_input_tokens,
                );
            }
            StreamEvent::MessageEnd { .. } => self.completed = true,
            _ => {}
        }
    }

    pub async fn finish(&mut self) -> Option<StreamEvent> {
        let destination = self.destination.take()?;
        // A rejected POST did not report a billable request. A completed
        // answer missing one or both counters has unknown cost, not $0.
        if !self.completed && self.usage.is_empty() {
            return None;
        }
        if matches!(&destination, UsageDestination::ApiKey(key) if key == "openrouter")
            && let Some(upstream) = self.upstream.take()
        {
            self.model = format!("{}@{upstream}", self.model);
        }
        destination
            .record(
                &self.model,
                self.tier.as_deref(),
                ResponseUsage {
                    input: self.usage.input_tokens,
                    output: self.usage.output_tokens,
                    read: self.usage.cache_read_input_tokens,
                    write: self.usage.cache_creation_input_tokens,
                    ttls: None,
                },
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metered_cost_does_not_convert_bad_or_subnano_amounts_to_free_calls() {
        assert_eq!(usd_nanos(0.0), Some(0));
        assert_eq!(usd_nanos(0.000_000_000_5), Some(1));
        assert_eq!(usd_nanos(0.302), Some(302_000_000));
        for amount in [f64::NAN, f64::INFINITY, -0.1, 1e-11, 1e100] {
            assert_eq!(usd_nanos(amount), None);
        }
    }

    #[test]
    fn terminal_absence_is_not_free_and_subscription_value_is_not_metered() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            let key = "openai:api-key";
            let model = "gpt-5.4";
            let empty = ResponseUsage::default();
            assert!(!empty.has_counts());
            let zero = ResponseUsage {
                input: Some(0),
                output: Some(0),
                ..empty
            };
            assert!(zero.has_counts());
            let mut request =
                AttemptUsage::new(Some(UsageDestination::ApiKey(key.into())), model, None);
            assert!(request.finish().await.is_none()); // disconnected before acceptance
            assert!(super::super::spend_snapshot(key).is_none());
            let api = UsageDestination::ApiKey(key.into());
            assert!(matches!(
                api.clone().record(model, None, zero).await,
                Some(StreamEvent::MeteredCost(Some(0)))
            ));
            assert!(matches!(
                api.record(model, None, empty).await,
                Some(StreamEvent::MeteredCost(None))
            ));
            for account in [
                UsageDestination::ChatGpt("work".into()),
                UsageDestination::Claude("work".into()),
            ] {
                assert!(account.record(model, None, empty).await.is_none());
            }
            for rows in [
                super::super::openai_oauth_usage_summary("work"),
                super::super::anthropic_oauth_usage_summary("work"),
            ] {
                assert!(
                    rows[0]
                        .1
                        .contains("tokens unknown · cost unknown (1 unpriced)"),
                    "{rows:?}"
                );
            }
            let spend = super::super::spend_snapshot(key).unwrap();
            assert_eq!(spend.all_time_usd, 0.0);
            assert_eq!(spend.all_time_unpriced_requests, 1);
        });
    }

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
