//! One-use completion receipts for a Claude sign-in in another terminal.
use super::claude;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

tokio::task_local! {
    static VALIDATION_TOKENS: Arc<Mutex<ValidationGrant>>;
}

struct ValidationGrant {
    tokens: claude::ClaudeCredentials,
    source: Option<claude::ExternalClaudeRefreshSource>,
}

/// Follow successful refresh commits in this validation and its owned request tasks.
pub async fn with_validation_refreshes(
    credentials: claude::ClaudeCredentials,
    validation: impl std::future::Future<Output = Result<()>>,
) -> Result<claude::ClaudeCredentials> {
    let source = claude::ExternalClaudeRefreshSource::capture_optional(
        &credentials.access_token,
        &credentials.refresh_token,
    )?;
    track_validation(credentials, source, validation).await
}

pub async fn with_validation_refreshes_from_source(
    credentials: claude::ClaudeCredentials,
    source: LoginSource,
    validation: impl std::future::Future<Output = Result<()>>,
) -> Result<claude::ClaudeCredentials> {
    source_allowed(&source)?;
    let proof = claude::ExternalClaudeRefreshSource::capture_login(&credentials, &source)?;
    track_validation(credentials, proof, validation).await
}

async fn track_validation(
    credentials: claude::ClaudeCredentials,
    source: Option<claude::ExternalClaudeRefreshSource>,
    validation: impl std::future::Future<Output = Result<()>>,
) -> Result<claude::ClaudeCredentials> {
    let credentials = match &source {
        Some(source) => source.reload()?,
        None => credentials,
    };
    VALIDATION_TOKENS
        .scope(
            Arc::new(Mutex::new(ValidationGrant {
                tokens: credentials,
                source,
            })),
            async {
                validation.await?;
                VALIDATION_TOKENS.with(|tokens| {
                    tokens
                        .lock()
                        .map(|grant| grant.tokens.clone())
                        .map_err(|_| {
                            anyhow::anyhow!("Claude validation refresh proof lock poisoned")
                        })
                })
            },
        )
        .await
}

/// Capture before spawning; unrelated background tasks must not join the login proof.
pub fn inherit_validation_refreshes<F: std::future::Future>(
    future: F,
) -> impl std::future::Future<Output = F::Output> {
    let tokens = VALIDATION_TOKENS.try_with(Arc::clone);
    async move {
        match tokens {
            Ok(tokens) => VALIDATION_TOKENS.scope(tokens, future).await,
            Err(_) => future.await,
        }
    }
}

pub(in crate::auth) fn validation_credentials() -> Result<Option<claude::ClaudeCredentials>> {
    let Ok(tokens) = VALIDATION_TOKENS.try_with(Arc::clone) else {
        return Ok(None);
    };
    let tokens = tokens
        .lock()
        .map_err(|_| anyhow::anyhow!("Claude validation refresh proof lock poisoned"))?
        .tokens
        .clone();
    Ok(Some(tokens))
}

pub(in crate::auth) fn validation_source() -> Result<Option<claude::ExternalClaudeRefreshSource>> {
    let Ok(grant) = VALIDATION_TOKENS.try_with(Arc::clone) else {
        return Ok(None);
    };
    let source = grant
        .lock()
        .map_err(|_| anyhow::anyhow!("Claude validation refresh proof lock poisoned"))?
        .source
        .clone();
    Ok(source)
}

pub(in crate::auth) fn validation_refresh_label() -> Result<Option<String>> {
    let Some(tokens) = validation_credentials()? else {
        return Ok(None);
    };
    let auth = claude::load_auth_file()?;
    let mut matches = auth.anthropic_accounts.iter().filter(|account| {
        account.access == tokens.access_token && account.refresh == tokens.refresh_token
    });
    let label = matches.next().map(|account| account.label.clone());
    anyhow::ensure!(
        matches.next().is_none(),
        "Claude validation login matches more than one saved account"
    );
    // Allocate without saving; refresh CAS must still check approval before committing.
    Ok(Some(match label {
        Some(label) => label,
        None => claude::next_account_label()?,
    }))
}

pub(in crate::auth) fn follow_validation_refresh(
    previous_refresh: &str,
    access: &str,
    refresh: &str,
    expires: i64,
) -> bool {
    matches!(
        VALIDATION_TOKENS.try_with(|tokens| {
            let Ok(mut grant) = tokens.lock() else {
                return false;
            };
            let tokens = &mut grant.tokens;
            if previous_refresh.trim().is_empty() || tokens.refresh_token != previous_refresh {
                return false;
            }
            tokens.access_token = access.into();
            tokens.refresh_token = refresh.into();
            tokens.expires_at = expires;
            true
        }),
        Ok(true)
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginSource {
    Native,
    File(PathBuf),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompletedLogin {
    source: LoginSource,
    pub fingerprint: String,
    pub saved_account: Option<String>,
    persisted_default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_fingerprint: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    attempt: String,
    #[serde(default)]
    claimed: bool,
    finished: bool,
    completed: Option<CompletedLogin>,
}

#[derive(Debug)]
pub struct LoginFlow {
    _directory: tempfile::TempDir,
    pub path: PathBuf,
    pub attempt: String,
}

impl LoginFlow {
    pub fn new() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("jcode-claude-login-")
            .tempdir()?;
        let path = directory.path().join("result.json");
        let attempt = uuid::Uuid::new_v4().to_string();
        crate::storage::write_json_secret(
            &path,
            &Receipt {
                attempt: attempt.clone(),
                claimed: false,
                finished: false,
                completed: None,
            },
        )?;
        Ok(Self {
            _directory: directory,
            path,
            attempt,
        })
    }

    pub fn cancel(&self) -> Result<()> {
        let _lock = super::account_store::lock_store(self._directory.path(), "result.json")?;
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn result(&self) -> Result<Option<Option<CompletedLogin>>> {
        let receipt = read_receipt(&self.path)?;
        anyhow::ensure!(
            receipt.attempt == self.attempt,
            "Claude login completion belongs to another attempt"
        );
        Ok(receipt.finished.then_some(receipt.completed))
    }
}

fn read_receipt(path: &Path) -> Result<Receipt> {
    anyhow::ensure!(
        path.is_absolute(),
        "Claude login completion path must be absolute"
    );
    let path = crate::storage::validate_external_auth_file(path)?;
    anyhow::ensure!(
        std::fs::metadata(&path)?.len() <= 16_384,
        "Claude login completion is too large"
    );
    crate::storage::read_json(&path)
}

pub fn claim(path: &Path) -> Result<String> {
    let parent = path
        .parent()
        .context("Missing Claude login flow directory")?;
    read_receipt(path)?;
    let _lock = super::account_store::lock_store(parent, "result.json")?;
    let mut receipt = read_receipt(path)?;
    anyhow::ensure!(
        !receipt.claimed && !receipt.finished && receipt.completed.is_none(),
        "Claude login attempt is already finished"
    );
    uuid::Uuid::parse_str(&receipt.attempt).context("Invalid Claude login attempt")?;
    receipt.claimed = true;
    crate::storage::write_json_secret(path, &receipt)?;
    Ok(receipt.attempt)
}

pub fn finish(path: &Path, attempt: &str, completed: Option<CompletedLogin>) -> Result<()> {
    let parent = path
        .parent()
        .context("Missing Claude login flow directory")?;
    read_receipt(path)?;
    let _lock = super::account_store::lock_store(parent, "result.json")?;
    let receipt = read_receipt(path)?;
    anyhow::ensure!(
        receipt.claimed && !receipt.finished && receipt.attempt == attempt,
        "Claude login completion belongs to another attempt"
    );
    crate::storage::write_json_secret(
        path,
        &Receipt {
            attempt: attempt.into(),
            claimed: true,
            finished: true,
            completed,
        },
    )
}

pub fn fingerprint(credentials: &claude::ClaudeCredentials) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update((credentials.access_token.len() as u64).to_le_bytes());
    hash.update(credentials.access_token.as_bytes());
    hash.update(credentials.refresh_token.as_bytes());
    hex::encode(hash.finalize())
}

pub fn capture(
    credentials: &claude::ClaudeCredentials,
    source: LoginSource,
    acquired: Option<&CompletedLogin>,
) -> Result<CompletedLogin> {
    source_allowed(&source)?;
    let proof = claude::ExternalClaudeRefreshSource::capture_login(credentials, &source)?;
    let current;
    let credentials = match &proof {
        Some(proof) => {
            current = proof.reload()?;
            &current
        }
        None => credentials,
    };
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    let auth = claude::load_auth_file()?;
    let mut matches = auth.anthropic_accounts.iter().filter(|account| {
        account.access == credentials.access_token && account.refresh == credentials.refresh_token
    });
    let saved_account = matches.next().map(|account| account.label.clone());
    anyhow::ensure!(
        matches.next().is_none(),
        "Claude login matches more than one saved account"
    );
    if let Some(acquired) = acquired {
        anyhow::ensure!(
            acquired.source == source
                && acquired
                    .saved_account
                    .as_ref()
                    .is_none_or(|label| saved_account.as_ref() == Some(label)),
            "Claude login credential source or saved account changed during validation"
        );
    }
    let file_fingerprint = if matches!(source, LoginSource::File(_)) {
        Some(match acquired {
            Some(login) => login
                .file_fingerprint
                .clone()
                .unwrap_or_else(|| login.fingerprint.clone()),
            None => fingerprint(&claude::load_claude_code_credentials()?),
        })
    } else {
        None
    };
    let completed = CompletedLogin {
        source,
        fingerprint: fingerprint(credentials),
        saved_account,
        persisted_default: auth.active_anthropic_account,
        file_fingerprint,
    };
    validate(&completed)?;
    anyhow::ensure!(
        selected_login_matches(&completed)?,
        "Claude login selection changed before completion"
    );
    Ok(completed)
}

fn selected_login_matches(completed: &CompletedLogin) -> Result<bool> {
    Ok(fingerprint(&claude::load_credentials()?) == completed.fingerprint)
}

fn source_allowed(source: &LoginSource) -> Result<()> {
    let allowed = match source {
        LoginSource::Native => claude::native_source_allowed(),
        LoginSource::File(path) => {
            let source = claude::ExternalClaudeAuthSource::ClaudeCode;
            source.path()? == *path
                && crate::config::Config::external_auth_source_allowed_for_path(
                    source.source_id(),
                    path,
                )
        }
    };
    anyhow::ensure!(
        allowed,
        "Claude credential approval was revoked or its source changed during login"
    );
    Ok(())
}

/// Apply only the result this attempt produced, preserving a later local choice.
pub fn apply(completed: &CompletedLogin, expected_override: Option<&str>) -> Result<()> {
    let _lock = super::account_store::lock_store(&crate::storage::jcode_dir()?, "auth.json")?;
    anyhow::ensure!(
        claude::get_active_account_override().as_deref() == expected_override,
        "Claude account selection changed while login was running"
    );
    validate(completed)?;
    let previous = claude::get_active_account_override();
    claude::set_active_account_override(completed.saved_account.clone());
    let result = (|| {
        source_allowed(&completed.source)?;
        anyhow::ensure!(
            selected_login_matches(completed)?,
            "Another credential source takes precedence over the completed login"
        );
        Ok(())
    })();
    if result.is_err() {
        claude::set_active_account_override(previous);
    }
    result
}

fn validate(completed: &CompletedLogin) -> Result<()> {
    source_allowed(&completed.source)?;
    if let Some(original) = &completed.file_fingerprint {
        anyhow::ensure!(
            matches!(completed.source, LoginSource::File(_))
                && fingerprint(&claude::load_claude_code_credentials()?) == *original,
            "Claude Code credential file changed during login"
        );
    }
    let auth = claude::load_auth_file()?;
    anyhow::ensure!(
        auth.active_anthropic_account == completed.persisted_default,
        "Saved Claude account selection changed after login completed"
    );
    if let Some(label) = &completed.saved_account {
        anyhow::ensure!(
            fingerprint(&claude::load_credentials_for_account(label)?) == completed.fingerprint,
            "Completed Claude login was replaced; retry sign-in"
        );
    }
    Ok(())
}

pub fn with_verified_receipt<T>(
    path: &Path,
    attempt: &str,
    fingerprint: &str,
    apply: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let parent = path
        .parent()
        .context("Missing Claude login flow directory")?;
    let _lock = super::account_store::lock_store(parent, "result.json")?;
    let receipt = read_receipt(path)?;
    anyhow::ensure!(
        receipt.finished && receipt.attempt == attempt,
        "Claude login was canceled or superseded"
    );
    let completed = receipt.completed.context("Claude login did not succeed")?;
    anyhow::ensure!(
        completed.fingerprint == fingerprint,
        "Claude login result changed"
    );
    validate(&completed)?;
    apply()
}

impl Drop for LoginFlow {
    fn drop(&mut self) {
        if let Err(error) = self.cancel() {
            crate::logging::debug(&format!("Could not retire Claude sign-in receipt: {error}"));
        }
    }
}
