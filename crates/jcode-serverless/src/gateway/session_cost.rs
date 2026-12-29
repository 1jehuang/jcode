//! Display-only session subtotal. The turn lease serializes writers, including
//! boot recovery and handoff legs. A separate bounded, tenant-local snapshot
//! lets phones refresh without loading messages, attachments or a workspace.
use super::{
    LiveTurnProgress, TenantContext, TurnCheckpoint, account_oauth_mode,
    cancellation::{LiveProgress, TurnCancellations, current_progress},
    turns::StoredTranscript,
    valid_served_model,
};
use jcode_provider_core::SessionApiCost;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Read};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Serving {
    provider: String,
    selected_model: Option<String>,
    served_model: String,
    oauth: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Display {
    turns: usize,
    // Zero carries coverage forward internally (e.g. OAuth-only history),
    // but is not by itself proof of a priced response. Never display it.
    total: SessionApiCost,
    serving: Option<Serving>,
    handoff: bool,
}

fn path(session: &str) -> String {
    format!("session-display-v1/{session}")
}

fn load(ctx: &TenantContext, id: &str) -> Option<Display> {
    // This sidecar is optional. Missing or malformed data must not prevent
    // execution or override the last receipt stored with the transcript.
    let Ok(file) = ctx.store().scoped_reader(path(id)) else {
        return None;
    };
    let Ok(display) = serde_json::from_reader(BufReader::new(file.take(4096))) else {
        return None;
    };
    Some(display)
}

pub(super) fn clear(ctx: &TenantContext, id: &str) -> anyhow::Result<()> {
    let path = path(id);
    if ctx.store().read_optional(&path)?.is_some() {
        ctx.store().remove_scoped(path)?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Session {
    prior: Display,
    provider: &'static str,
    selected_model: Option<String>,
    leg: Option<SessionApiCost>,
}

impl Session {
    fn total(&self) -> SessionApiCost {
        let mut total = self.prior.total;
        if let Some(leg) = self.leg {
            total.partial |= leg.partial;
            match total.nanos.checked_add(leg.nanos) {
                Some(nanos) => total.nanos = nanos,
                None => total.partial = true,
            }
        }
        total
    }

    fn serving(&self, progress: &LiveTurnProgress) -> Option<Serving> {
        if progress.served_account.is_none() && progress.served_model.is_none() {
            return self.prior.serving.clone();
        }
        let Ok(oauth) = account_oauth_mode(self.provider, progress.served_account.as_deref()?)
        else {
            return None;
        };
        let model = progress
            .served_model
            .as_deref()
            .filter(|m| valid_served_model(m))?;
        Some(Serving {
            provider: self.provider.into(),
            selected_model: self.selected_model.clone(),
            served_model: model.to_owned(),
            oauth,
        })
    }
}

impl LiveTurnProgress {
    fn update_cost(&mut self) {
        let Some(session) = &self.serving_updates.session else {
            return;
        };
        let total = session.total();
        let visible = (total.nanos != 0).then_some(total);
        if self.session_api_cost != visible {
            self.session_api_cost = visible;
            self.seq += 1;
        }
    }

    fn display(&self) -> Option<Display> {
        let session = self.serving_updates.session.as_ref()?;
        Some(Display {
            turns: session.prior.turns,
            total: session.total(),
            serving: session.serving(self),
            handoff: false,
        })
    }
}

/// Capture only the accepted coordinator's sink. Each observation replaces
/// the entire leg, so cumulative frames and token corrections never stack.
pub fn live_api_cost_reporter() -> Option<impl Fn(SessionApiCost) + Send + Sync + 'static> {
    let progress = current_progress()?;
    Some(move |leg| {
        progress.update(|p| {
            if let Some(session) = &mut p.serving_updates.session {
                session.leg = Some(leg);
                p.update_cost();
            }
        });
    })
}

impl LiveProgress {
    pub(super) fn begin_session_cost(
        &self,
        ctx: &TenantContext,
        cp: &TurnCheckpoint,
        transcript: &StoredTranscript,
        resumed: bool,
    ) {
        let turns = transcript.turns.len();
        let context = cp.context.as_ref();
        let mut prior = load(ctx, &cp.session_id)
            .filter(|d| d.turns == turns)
            .unwrap_or_else(|| Display {
                turns,
                total: transcript.last_session_api_cost.unwrap_or(SessionApiCost {
                    nanos: 0,
                    partial: turns != 0 || context.is_some_and(|c| !c.history.is_empty()),
                }),
                serving: None,
                handoff: false,
            });
        // A draining older gateway did not measure its leg. Never backfill
        // from the all-account API-equivalent aggregate in a handoff.
        prior.total.partial |= resumed && !prior.handoff;
        let selected_model = context
            .and_then(|c| c.route.as_ref())
            .filter(|r| valid_served_model(&r.model))
            .map(|r| r.model.clone());
        self.update(|p| {
            p.serving_updates.session = Some(Box::new(Session {
                prior,
                provider: match cp.provider.as_str() {
                    "anthropic" => "anthropic",
                    "openai" => "openai",
                    _ => "",
                },
                selected_model,
                leg: None,
            }));
            p.update_cost();
        });
    }

    /// Persist accepted work even on cancellation or error. The exact GET
    /// receipt is stored separately, atomically with its completed reply.
    pub(super) fn save_session_cost(
        &self,
        ctx: &TenantContext,
        id: &str,
        completed: bool,
        handoff: bool,
    ) {
        let display = {
            let p = self.snapshot();
            let Some(mut display) = p.display() else {
                return;
            };
            display.turns += usize::from(completed);
            display.handoff = handoff;
            if p.serving_updates
                .session
                .as_ref()
                .is_some_and(|s| s.prior == display)
            {
                return;
            }
            display
        };
        if let Ok(data) = serde_json::to_vec(&display)
            && ctx.store().replace_scoped(path(id), &data).is_err()
        {
            super::oplog::log("session display unavailable for reattachment");
        }
    }
}

pub(super) fn mobile_snapshot(
    ctx: &TenantContext,
    id: &str,
    active: &TurnCancellations,
    provider: &str,
    selected_model: Option<&str>,
    output: &mut serde_json::Value,
) {
    let tenant = ctx.tenant_id().as_key();
    let Some(display) = active
        .active_turn_id(tenant, id)
        .and_then(|token| active.live_progress(tenant, id, &token))
        .and_then(|p| p.snapshot().display())
        .or_else(|| load(ctx, id))
    else {
        return;
    };
    if display.total.nanos != 0 {
        output["session_api_cost"] = serde_json::json!(display.total);
    }
    // Subscription labels, account keys, and request details stay private.
    // A changed selection is not evidence about the newly selected model.
    if let Some(last) = display.serving
        && last.provider == provider
        && selected_model.is_none_or(|m| last.selected_model.as_deref() == Some(m))
        && valid_served_model(&last.served_model)
    {
        output["served_model"] = last.served_model.into();
        output["auth_method"] = if last.oauth { "oauth" } else { "api_key" }.into();
    }
}
