//! Read-only live presence for phone messages. An agent lock may be held for
//! the entire turn. Never open a second provider or consult the default login.
use super::{DaemonSessions, LiveSession, LiveSessionContext};
use crate::agent::MobileReceipts;
use crate::auth::{account_pool, account_store};
use crate::mobile_runner::MobileRuntime;
use crate::provider::Provider;
use crate::server::state::provider_for_session;
use crate::serverless_client::ServerlessGatewayProvider;
use crate::tool::remote_exec;
use jcode_provider_core::{DualAuthProvider, ResolvedCredential, ServingAuth, parse_provider_hint};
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
    receipts: Option<MobileReceipts>,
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
            let owner = agents.get(id)?;
            // A busy turn may hold the agent for minutes. Prefer its published
            // observer, then fall back to session and member metadata without waiting.
            let agent = owner.try_lock();
            let (provider, receipts) = match host.sessions.mobile_observer(id) {
                Some((provider, receipts)) => (Some(provider), Some(receipts)),
                None => match &agent {
                    Ok(agent) => (Some(agent.provider_handle()), None),
                    Err(_) => (provider_for_session(id), None),
                },
            };
            let cwd = match agent {
                Ok(agent) => agent.working_dir().map(PathBuf::from),
                Err(_) => None,
            }
            .or_else(|| member.working_dir.clone());
            Some(Source {
                id: id.clone(),
                provider,
                receipts,
                cwd,
                // Older registrations may have only member metadata.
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
    fn runtime(&self) -> Option<MobileRuntime> {
        self.provider
            .as_deref()
            .map(Provider::name)
            .or(self.member_provider.as_deref())
            .map(|name| {
                if name == "serverless" {
                    MobileRuntime::Serverless
                } else {
                    MobileRuntime::Local
                }
            })
    }

    fn route_context(
        &self,
        execution: Option<String>,
        repo: Option<String>,
        include_mask: bool,
    ) -> Option<LiveSessionContext> {
        let runtime = self.runtime();
        let provider = self.provider.as_deref();
        let selected = provider
            .map(Provider::model)
            .or_else(|| self.member_model.clone());
        let observed = match (&self.receipts, provider, selected.as_deref()) {
            (Some(receipts), Some(p), Some(model)) => {
                receipts.snapshot(&self.id, p.name(), model)?
            }
            _ => Default::default(),
        };
        let auth = provider.and_then(|p| match p.serving_auth_method().or(observed.auth) {
            Some(ServingAuth::Oauth) => Some(ResolvedCredential::Oauth),
            Some(ServingAuth::ApiKey) => Some(ResolvedCredential::ApiKey),
            Some(_) => None,
            None => p.active_resolved_credential().or_else(|| {
                // A direct runtime may only expose an explicit pin. Never
                // resolve Auto ourselves or reuse a relay's pre-failover pin.
                let family =
                    DualAuthProvider::from_active_provider(parse_provider_hint(p.name())?)?;
                Some(
                    p.credential_mode()
                        .auth_route(family)?
                        .resolved_credential(),
                )
            }),
        });
        let masked = match (include_mask, auth, provider) {
            (true, Some(ResolvedCredential::Oauth), Some(provider)) => masked_identity(provider),
            _ => None,
        };
        let model = provider
            .and_then(Provider::serving_model)
            .or(observed.model)
            .or(selected);
        let mut context = LiveSessionContext::new(runtime, execution, repo, model, auth, masked)?;
        if let Some(p) = provider {
            let family = p.serving_provider();
            let cost = p.session_api_cost(&self.id).or(observed.cost);
            context.include_provider(family.as_deref().unwrap_or_else(|| p.name()), cost);
            if runtime == Some(MobileRuntime::Serverless)
                && let Some(rows) = p.execution_environments(&self.id)
            {
                context.include_execution_environments(rows);
            }
        } else if let Some(name) = self.member_provider.as_deref() {
            context.include_provider(name, None);
        }
        Some(context)
    }

    fn context(&self, machine: &str) -> Option<LiveSessionContext> {
        let provider = self.provider.as_deref();
        let runtime = self.runtime();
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
        let root = self.cwd.as_deref().and_then(repo_root);
        let mut context = self.route_context(
            execution,
            root.and_then(|dir| Some(dir.file_name()?.to_str()?.to_owned())),
            true,
        )?;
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

/// A passive, explicitly requested Info subset for persistent Cloud VMs. No
/// session load, catalog refresh, account identity, repo probe or agent lock.
pub(in crate::server) async fn mobile_session_info(
    sessions: &super::SessionAgents,
    id: &str,
) -> anyhow::Result<(serde_json::Value, String)> {
    use anyhow::Context;
    let (provider, receipts) = sessions
        .mobile_observer(id)
        .context("Session is not active")?;
    let source = Source {
        id: id.to_owned(),
        provider: Some(provider),
        receipts: Some(receipts),
        cwd: None,
        member_model: None,
        member_provider: None,
    };
    static PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let permit = PROBES
        .try_acquire()
        .context("Session observation is busy")?;
    let probe = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        source.route_context(None, None, false)
    });
    let context = tokio::time::timeout(Duration::from_millis(500), probe)
        .await??
        .context("Session changed during observation")?;
    let mut data = serde_json::to_value(context)?;
    data["mobile_session"] = true.into();
    data["session_id"] = id.into();
    Ok((data, String::new()))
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
