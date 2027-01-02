//! Rolling upgrades have three independent versions. A build revision identifies
//! an executor, a protocol range describes its clients, and the checkpoint format
//! describes its successors. None is a credential or an update download source.
use super::{GatewayMetrics, cancellation::LiveProgress, handoff, metrics};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

pub const CAPABILITY: &str = "runtime.upgrade.v1";
pub const WORKSPACE: &str = "handoff.workspace.v1";
pub const MOBILE: &str = "handoff.mobile.v1";
pub const HEADER: &str = "x-jcode-connection-protocol";
// A client offers its highest version and supports earlier versions. A gateway
// must continue serving old clients until a compatible client release is out.
pub const PROTOCOL: u16 = 2;
const LEGACY: u16 = 1;
const MIN_PROTOCOL: u16 = LEGACY;
pub(super) const CHECKPOINT: u16 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    pub revision: String,
    pub semver: String,
    pub protocol: u16,
    pub min_protocol: u16,
    pub checkpoint: u16,
    /// Set only on a drain target, from the controller's verified capability
    /// intersection. A protocol number alone does not install a resume route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<String>,
}

fn revision(value: &str) -> bool {
    (7..=40).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_hexdigit())
}

impl Runtime {
    pub(super) fn current() -> Self {
        // Never publish arbitrary operator environment strings in public health.
        let deployed = metrics::deployment_revision();
        let hash = jcode_build_meta::git_hash();
        Self {
            revision: if revision(&deployed) {
                deployed
            } else if revision(hash) {
                hash.into()
            } else {
                "unknown".into()
            },
            semver: jcode_build_meta::semver().to_owned(),
            protocol: PROTOCOL,
            min_protocol: MIN_PROTOCOL,
            checkpoint: CHECKPOINT,
            handoffs: Vec::new(),
        }
    }

    pub fn valid(&self) -> bool {
        (revision(&self.revision) || self.revision == "unknown")
            && (1..=48).contains(&self.semver.len())
            && self
                .semver
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
            && self.min_protocol > 0
            && self.min_protocol <= self.protocol
            && self.checkpoint > 0
            && self.handoffs.len() <= 2
            && self
                .handoffs
                .iter()
                .all(|name| matches!(name.as_str(), WORKSPACE | MOBILE))
            && self.handoffs.windows(2).all(|pair| pair[0] < pair[1])
    }

    pub(super) fn can_resume(&self, mobile: bool) -> bool {
        let capability = if mobile { MOBILE } else { WORKSPACE };
        self.protocol >= 2 && self.handoffs.iter().any(|c| c == capability)
    }

    pub fn accepts(&self, offered: u16) -> bool {
        offered >= self.min_protocol
    }

    pub fn instruction(&self, offered: u16) -> String {
        format!(
            "Cloud runtime v{} ({}) requires connection protocol v{} or newer. Your client supports v{}. Upgrade Jcode or rebuild your modified client with support for this protocol, then reconnect.",
            self.semver, self.revision, self.min_protocol, offered
        )
    }
}

pub(super) fn offer(value: &str) -> Option<u16> {
    let Ok(n) = value.parse::<u16>() else {
        return None;
    };
    (n > 0 && n.to_string() == value).then_some(n)
}

/// Additive display metadata, never model history, an interleave or work evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub current: Runtime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Runtime>,
    pub stage: Stage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Running,
    Waiting,
    ClientUpdate,
    CheckpointMismatch,
    ConnectionBound,
    GrantExpiring,
    UnknownOutcome,
    WaitingForTasks,
    WaitingForInput,
    WorkspaceBound,
    AuthorizationBound,
    StateTooLarge,
    Moving,
    #[serde(other)]
    Unknown,
}

impl Stage {
    pub(super) fn can_retry(self) -> bool {
        matches!(
            self,
            Self::Waiting
                | Self::WaitingForTasks
                | Self::WaitingForInput
                | Self::WorkspaceBound
                | Self::AuthorizationBound
                | Self::StateTooLarge
        )
    }
}

pub(super) struct Client {
    offered: Option<u16>,
    expires: Option<u64>,
    workspace: Option<bool>,
}

impl Client {
    fn stage(&self, draining: bool, target: Option<&Runtime>) -> Stage {
        if !draining {
            return Stage::Running;
        }
        if let Some(next) = target {
            if !next.accepts(self.offered.unwrap_or(LEGACY)) {
                return Stage::ClientUpdate;
            }
            if next.checkpoint != CHECKPOINT {
                return Stage::CheckpointMismatch;
            }
        }
        if let Some(mobile) = self.workspace
            && !target.is_some_and(|t| t.can_resume(mobile))
        {
            return Stage::ConnectionBound;
        }
        match self.expires {
            None => Stage::ConnectionBound,
            Some(until) if !handoff::enough_time(until) => Stage::GrantExpiring,
            Some(_) => Stage::Waiting,
        }
    }
}

impl LiveProgress {
    fn announce(&self, draining: bool, target: Option<&Runtime>) {
        let Some(client) = self.upgrade.get() else {
            return;
        };
        let stage = client.stage(draining, target);
        self.update(|p| {
            // A pre-negotiation peer needs no extra frame in ordinary operation.
            // On a planned drain even legacy receipts must obey the target fence.
            if client.offered.is_none() && target.is_none() && p.runtime.is_none() {
                return;
            }
            let notice = Notice {
                current: Runtime::current(),
                target: target.cloned(),
                stage,
            };
            if p.runtime.as_deref() != Some(&notice) {
                p.runtime = Some(Box::new(notice));
                p.seq += 1;
            }
        });
    }
}

impl GatewayMetrics {
    /// Register under the same lock as drain so no admission can miss a change.
    pub(super) fn track_runtime(
        &self,
        progress: &LiveProgress,
        offered: Option<u16>,
        expires: Option<u64>,
        workspace: Option<bool>,
    ) {
        progress.upgrade.get_or_init(|| Client {
            offered,
            expires,
            workspace,
        });
        progress.announce(
            self.draining.load(Ordering::Acquire),
            self.successor.as_ref(),
        );
    }

    pub(super) fn change_route(&mut self, draining: bool, target: Option<Runtime>) {
        // Publish the compatibility fence before any tool boundary can observe
        // a new drain. On rollback close it before clearing the old target.
        self.draining.store(false, Ordering::Release);
        self.successor = target;
        for progress in self.cancellations.active_progress() {
            progress.announce(draining, self.successor.as_ref());
        }
        self.draining.store(draining, Ordering::Release);
    }
}

pub(super) fn drain_target(draining: bool, body: &[u8]) -> Result<Option<Runtime>, ()> {
    if body.is_empty() {
        return Ok(None);
    }
    if !draining || body.len() > 512 {
        return Err(());
    }
    let next: Runtime = serde_json::from_slice(body).map_err(|_| ())?;
    if !next.valid() || !revision(&next.revision) || next.revision == Runtime::current().revision {
        return Err(());
    }
    Ok(Some(next))
}
