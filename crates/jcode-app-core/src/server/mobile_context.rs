//! Read-only live presence for phone messages. An agent lock may be held for
//! the entire turn. Never open a second provider or consult the default login.
use super::{DaemonSessions, LiveSession, LiveSessionContext};
use crate::auth::{account_pool, account_store};
use crate::mobile_runner::MobileRuntime;
use crate::provider::Provider;
use crate::server::state::provider_for_session;
use crate::serverless_client::ServerlessGatewayProvider;
use crate::tool::remote_exec;
use jcode_provider_core::ResolvedCredential;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
#[path = "mobile_context_tests.rs"]
mod tests;

struct Source {
    id: String,
    provider: Option<Arc<dyn Provider>>,
    cwd: Option<PathBuf>,
    member_model: Option<String>,
    member_provider: Option<String>,
}

fn sources(host: &DaemonSessions, sessions: &[LiveSession]) -> Vec<Source> {
    let (Ok(agents), Ok(members)) = (host.sessions.try_read(), host.swarm.members.try_read())
    else {
        return Vec::new();
    };
    sessions
        .iter()
        .filter_map(|session| {
            let id = &session.session_id;
            let member = members.get(id)?;
            let (provider, cwd) = match agents.get(id)?.try_lock() {
                Ok(agent) => (
                    Some(agent.provider_handle()),
                    agent.working_dir().map(PathBuf::from),
                ),
                Err(_) => (provider_for_session(id), None),
            };
            let cwd = cwd.or_else(|| member.working_dir.clone());
            Some(Source {
                id: id.clone(),
                provider,
                cwd,
                // A busy headless member may never have had a control handle.
                member_model: member.runtime.model.clone(),
                member_provider: member.runtime.provider.clone(),
            })
        })
        .collect()
}

/// A worktree's .git may be a directory or a pointer file. Do not invoke git,
/// read the pointer, or send any part of the path above the worktree root.
pub(super) fn repo_root(cwd: &Path) -> Option<&Path> {
    if !cwd.is_absolute() {
        return None;
    }
    for dir in cwd.ancestors().take(32) {
        match std::fs::symlink_metadata(dir.join(".git")) {
            Ok(m) if m.is_file() || m.is_dir() => return Some(dir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return None,
        }
    }
    None
}

/// A serverless receipt outranks the pin, including a failover to another
/// account. Never resolve a bare provider, slot number or unuploaded label.
fn vault_key(provider: &dyn Provider) -> Option<String> {
    if let Some(key) = provider.serving_account_key() {
        return Some(key);
    }
    let method = provider.active_route_api_method()?;
    let label = jcode_provider_core::oauth_account_label(&method)?;
    let (family, _) = method.split_once("-oauth@")?;
    Some(account_pool::account_key(family, Some(label)))
}

fn masked_identity(provider: &dyn Provider) -> Option<String> {
    if provider.name() != "serverless" {
        let email = provider.active_oauth_account_email()?;
        return Some(account_store::masked_account_name(Some(&email)));
    }
    let key = vault_key(provider)?;
    let (family, label) = key.split_once(':')?;
    if !matches!(family, "openai" | "claude")
        || label.is_empty()
        || !ServerlessGatewayProvider::vault_provider_keys().contains(&key)
    {
        return None;
    }
    let masked = account_store::provider_account_name(family, label);
    // The account store read can overlap a receipt, model change or failover.
    (vault_key(provider).as_ref() == Some(&key)).then_some(masked)
}

impl Source {
    fn context(&self, machine: &str) -> Option<LiveSessionContext> {
        let provider = self.provider.as_deref();
        let runtime = provider
            .map(Provider::name)
            .or(self.member_provider.as_deref())
            .map(|name| {
                if name == "serverless" {
                    MobileRuntime::Serverless
                } else {
                    MobileRuntime::Local
                }
            });
        // Interactive serverless sessions submit a reverse worker from this
        // computer. The runtime name alone never means tools run in the cloud.
        let remote_worker = remote_exec::has_remote_worker(&self.id);
        let execution = match runtime {
            Some(MobileRuntime::Serverless) => provider
                .and_then(Provider::execution_machine)
                .or_else(|| Some(machine.to_owned())),
            Some(MobileRuntime::Local) if remote_worker => remote_exec::list_envs(&self.id)
                .into_iter()
                .find(|e| e.active && e.online && e.name != remote_exec::DEFAULT_ENV_NAME)
                .map(|e| e.name),
            Some(MobileRuntime::Local) => Some(machine.to_owned()),
            None => None,
        }
        .map(|name| {
            if name.eq_ignore_ascii_case("jcode-cloud") {
                "Jcode Cloud".into()
            } else {
                name
            }
        });
        let auth = provider.and_then(Provider::active_resolved_credential);
        let masked = match (auth, provider) {
            (Some(ResolvedCredential::Oauth), Some(provider)) => masked_identity(provider),
            _ => None,
        };
        let root = self.cwd.as_deref().and_then(repo_root);
        let mut context = LiveSessionContext::new(
            runtime,
            execution,
            root.and_then(|dir| Some(dir.file_name()?.to_str()?.to_owned())),
            provider
                .map(Provider::model)
                .or_else(|| self.member_model.clone()),
            auth,
            masked,
        )?;
        if runtime == Some(MobileRuntime::Serverless)
            && let Some(rows) = provider.and_then(|p| p.execution_environments(&self.id))
        {
            context.include_execution_environments(rows);
        }
        // A remote worker can even have the same display name as this host.
        // Without a hosted provider handle we cannot check its active worker.
        if !remote_worker
            && (runtime == Some(MobileRuntime::Local) || provider.is_some())
            && let Some(root) = root
        {
            context.include_local_git(machine, root, &self.id);
        }
        Some(context)
    }
}

pub(super) async fn collect(
    host: &DaemonSessions,
    sessions: &[LiveSession],
    machine: &str,
) -> HashMap<String, LiveSessionContext> {
    // Account metadata and filesystem lookups can block. Never let a stuck
    // store stall message delivery or accumulate more blocked probes per poll.
    static PROBE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let Ok(permit) = PROBE.try_acquire() else {
        return HashMap::new();
    };
    let sources = sources(host, sessions);
    let machine = machine.to_owned();
    let probe = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        sources
            .into_iter()
            .filter_map(|s| s.context(&machine).map(|context| (s.id, context)))
            .collect()
    });
    match tokio::time::timeout(Duration::from_millis(500), probe).await {
        Ok(Ok(contexts)) => contexts,
        _ => HashMap::new(),
    }
}
