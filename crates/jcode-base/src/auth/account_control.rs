//! Purpose: Report login and account removal outcomes truthfully for one explicit provider account.
//! Invariants: Login success is reported only after the credential save returns; local removal never claims provider revocation.
//! Outbound module/file tree:
//! crates/jcode-base/src/auth/account_control.rs
//! ├── crates/jcode-base/src/auth/account_control_tests.rs
//! ├── crates/jcode-base/src/auth/claude.rs
//! ├── crates/jcode-base/src/auth/codex.rs
//! ├── crates/jcode-base/src/auth/mod.rs
//! ├── external: anyhow [runtime]
//! ├── external: std [runtime]
//! └── external: uuid [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/auth/account_control.rs
//! ├── crates/jcode-base/src/auth/account_control_tests.rs
//! └── crates/jcode-base/src/auth/mod.rs
use anyhow::Result;
use std::time::{Duration, Instant};

/// Hard ceiling on how long a browser/OAuth callback may stay pending.
pub const MAX_CALLBACK_TTL: Duration = Duration::from_secs(10 * 60);

/// Providers whose labeled multi-account stores this service controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountProvider {
    Claude,
    OpenAi,
}

/// Explicit provider and account target; no operation falls back to "active".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountTarget {
    pub provider: AccountProvider,
    pub account: String,
}

impl AccountTarget {
    pub fn new(provider: AccountProvider, account: impl Into<String>) -> Result<Self> {
        let account = account.into();
        anyhow::ensure!(
            !account.trim().is_empty(),
            "An explicit account label is required"
        );
        Ok(Self { provider, account })
    }
}

/// What happened to the locally stored credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalRemoval {
    Removed,
    NotFound,
}

/// What happened at the provider. Never reported as done without a real call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revocation {
    /// No provider revoke endpoint is implemented for this provider; the token
    /// may stay valid at the provider until it expires.
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalReceipt {
    pub target: AccountTarget,
    pub local: LocalRemoval,
    pub revocation: Revocation,
}

impl RemovalReceipt {
    pub fn summary(&self) -> String {
        let local = match self.local {
            LocalRemoval::Removed => "local credential removed",
            LocalRemoval::NotFound => "no local credential found",
        };
        format!(
            "{:?} account '{}': {local}; provider token revocation unsupported (token not revoked)",
            self.target.provider, self.target.account
        )
    }
}

fn store_has(provider: AccountProvider, account: &str) -> Result<bool> {
    Ok(match provider {
        AccountProvider::Claude => super::claude::list_accounts()?
            .iter()
            .any(|a| a.label == account),
        AccountProvider::OpenAi => super::codex::list_accounts()?
            .iter()
            .any(|a| a.label == account),
    })
}

/// Remove exactly one local credential. Other accounts and other providers'
/// stores are untouched; the provider-side token is not revoked.
pub fn remove_local_credential(target: &AccountTarget) -> Result<RemovalReceipt> {
    let local = if store_has(target.provider, &target.account)? {
        match target.provider {
            AccountProvider::Claude => super::claude::remove_account(&target.account)?,
            AccountProvider::OpenAi => super::codex::remove_account(&target.account)?,
        }
        LocalRemoval::Removed
    } else {
        LocalRemoval::NotFound
    };
    super::AuthStatus::invalidate_cache();
    Ok(RemovalReceipt {
        target: target.clone(),
        local,
        revocation: Revocation::Unsupported,
    })
}

/// Final result of one login attempt. Only `Saved` means a credential exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    /// `stored_account` is the label the store actually wrote, which may be
    /// canonicalized and differ from the requested target label.
    Saved {
        target: AccountTarget,
        stored_account: String,
    },
    Cancelled,
    Expired,
    StateMismatch,
    SaveFailed {
        error: String,
    },
}

/// One pending browser/OAuth login bound to a target, a CSRF state and a
/// deadline. Consumed by exactly one of `complete` or `cancel`.
#[derive(Debug)]
pub struct PendingLogin {
    target: AccountTarget,
    state: String,
    deadline: Instant,
}

impl PendingLogin {
    pub fn begin(target: AccountTarget, ttl: Duration, now: Instant) -> Self {
        Self {
            target,
            state: uuid::Uuid::new_v4().simple().to_string(),
            deadline: now + ttl.min(MAX_CALLBACK_TTL),
        }
    }

    pub fn target(&self) -> &AccountTarget {
        &self.target
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    /// Validate the callback, then run `save`. Success is reported only after
    /// `save` returns Ok; stores write atomically, so on failure the previous
    /// credential bytes remain.
    pub fn complete(
        self,
        returned_state: &str,
        now: Instant,
        save: impl FnOnce(&AccountTarget) -> Result<String>,
    ) -> LoginOutcome {
        if now > self.deadline {
            return LoginOutcome::Expired;
        }
        if returned_state != self.state {
            return LoginOutcome::StateMismatch;
        }
        match save(&self.target) {
            Ok(stored_account) => {
                super::AuthStatus::invalidate_cache();
                LoginOutcome::Saved {
                    target: self.target,
                    stored_account,
                }
            }
            // Keep only the error chain; callers must not log credential values.
            Err(err) => LoginOutcome::SaveFailed {
                error: format!("{err:#}"),
            },
        }
    }

    /// Abandon the login without touching any store.
    pub fn cancel(self) -> LoginOutcome {
        LoginOutcome::Cancelled
    }
}

#[cfg(test)]
#[path = "account_control_tests.rs"]
mod tests;
