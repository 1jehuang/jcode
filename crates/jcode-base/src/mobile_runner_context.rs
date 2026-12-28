//! Display-only mobile presence. Keep this wire type independent of session,
//! provider and account records: none of those are safe to serialize here.
use jcode_provider_core::{
    ActiveProvider, ExecutionEnvironment, ResolvedCredential, SessionApiCost, parse_provider_hint,
    provider_key, sanitize_execution_environments,
};
use serde::Serialize;
use std::path::Path;

#[path = "mobile_runner_git.rs"]
mod git;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MobileRuntime {
    Local,
    Serverless,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct LiveSessionContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<MobileRuntime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_environments: Option<Vec<ExecutionEnvironment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<git::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_api_cost: Option<SessionApiCost>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auth_method: Option<ResolvedCredential>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_masked_email: Option<String>,
    #[serde(skip_serializing_if = "super::LiveAccountUsage::is_empty")]
    pub(super) account_usage: super::LiveAccountUsage,
}

fn display_name(value: &str) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= 200
        && !value.contains(char::is_control)
        && !value.contains(['@', '\\', '=', '?'])
        && !value.starts_with("sk-")
}

fn basename(value: &str) -> bool {
    display_name(value) && !value.contains(['/', ':']) && !matches!(value, "." | "..")
}

/// Only the account store's two masked forms, never a raw address, label,
/// unknown-account placeholder or credential, even if a future host errs.
pub(super) fn valid_mask(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    let visible = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    value.chars().count() <= 254
        && !domain.is_empty()
        && domain
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'))
        && match local.chars().collect::<Vec<_>>().as_slice() {
            [first, '*'] => visible(*first),
            [first, '*', '*', '*', last] => visible(*first) && visible(*last),
            _ => false,
        }
}

impl LiveSessionContext {
    pub fn new(
        runtime: Option<MobileRuntime>,
        execution_machine: Option<String>,
        repo: Option<String>,
        model: Option<String>,
        auth_method: Option<ResolvedCredential>,
        account_masked_email: Option<String>,
    ) -> Option<Self> {
        let context = Self {
            runtime,
            execution_machine: execution_machine.filter(|v| basename(v)),
            execution_environments: None,
            repo: repo.filter(|v| basename(v)),
            git: None,
            // Model IDs may include a vendor prefix, but never the gateway
            // display placeholder, an account-qualified route or a URL.
            model: model.filter(|v| {
                display_name(v)
                    && !matches!(v.as_str(), "unknown" | "default")
                    && !v.contains(char::is_whitespace)
                    && !v.starts_with(['/', '.'])
                    && !v.contains("//")
                    && !v.contains("../")
            }),
            auth_method,
            provider: None,
            session_api_cost: None,
            account_masked_email: account_masked_email
                .filter(|v| auth_method == Some(ResolvedCredential::Oauth) && valid_mask(v)),
            account_usage: Default::default(),
        };
        (context != Self::default()).then_some(context)
    }

    /// Never copy a runtime name, custom profile or account-qualified route
    /// into presence. The only wire values are known provider families.
    pub fn include_provider(&mut self, name: &str, cost: Option<SessionApiCost>) {
        self.provider = parse_provider_hint(name).map(|family| match family {
            ActiveProvider::Claude => "anthropic",
            other => provider_key(other),
        });
        self.session_api_cost =
            cost.filter(|_| self.auth_method == Some(ResolvedCredential::ApiKey));
    }

    /// Only an authoritative hosted snapshot may suppress the legacy fallback
    /// with an explicit empty list. Never infer usage from attached machines.
    pub fn include_execution_environments(&mut self, rows: Vec<ExecutionEnvironment>) {
        if self.runtime == Some(MobileRuntime::Serverless) {
            self.execution_environments = sanitize_execution_environments(rows);
        }
    }

    /// Local runner only. Never publish Git without its validated worktree
    /// basename or for a different execution machine, even on a cache hit.
    pub fn include_local_git(&mut self, machine: &str, root: &Path, session: &str) {
        if self.execution_machine.as_deref() == Some(machine)
            && self.repo.is_some()
            && self.repo.as_deref() == root.file_name().and_then(|n| n.to_str())
        {
            self.git = git::cached(root);
            if let Some(summary) = &mut self.git {
                let receipts = crate::mobile_sync::commits::receipts(session);
                summary.mark_session(|hash| {
                    receipts
                        .iter()
                        .any(|r| jcode_core::git_receipt::matches(r, hash))
                });
            }
        }
    }
}
