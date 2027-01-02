//! A phone may supply exactly one new user message, never a policy, router,
//! lease, continuation body, history, worker preference or terminal result.
use super::*;
use crate::gateway::{TurnContext, TurnRequest, mobile};
use anyhow::Context;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    session_id: String,
    revision: Option<String>,
    after_turn_id: Option<String>,
    content: String,
    #[serde(default)]
    images: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub(in crate::gateway) struct Base {
    revision: Option<String>,
    after_turn_id: Option<String>,
}

impl Base {
    pub(super) fn committed(turn: String) -> Self {
        Self {
            revision: Some(turn),
            after_turn_id: None,
        }
    }
}

pub(in crate::gateway) async fn message(
    provider: &str,
    body: &[u8],
) -> Result<(String, TurnRequest, Base)> {
    let Message {
        session_id,
        revision,
        after_turn_id,
        content,
        images,
    } = serde_json::from_slice(body)?;
    ensure!(
        native_id(&session_id)
            && (revision.is_some() || after_turn_id.is_some())
            && revision.iter().chain(&after_turn_id).all(|id| uuid(id)),
        "invalid native session or revision"
    );
    let req = user_message(provider, content, images).await?;
    Ok((
        session_id,
        req,
        Base {
            revision,
            after_turn_id,
        },
    ))
}

pub(super) async fn user_message(
    provider: &str,
    mut content: String,
    images: Vec<(String, String)>,
) -> Result<TurnRequest> {
    ensure!(
        content.len() <= 200_000 && images.len() <= 4,
        "invalid native message"
    );
    // Desktop reconciliation needs a nonempty caption even for a photo-only
    // turn. Keep the actual media in the gateway's authoritative history.
    if content.trim().is_empty() {
        ensure!(!images.is_empty(), "empty native message");
        content = "Media attached.".into();
    }
    let (content, current) = tokio::task::spawn_blocking(move || -> Result<_> {
        ensure!(
            images
                .iter()
                .all(|(mime, data)| mobile::valid_media(mime, data)),
            "invalid native attachment"
        );
        let message = jcode_message_types::Message::user_with_images(&content, images);
        Ok((content, serde_json::to_value(message)?))
    })
    .await??;
    let req = TurnRequest {
        provider: provider.to_owned(),
        prompt: content,
        plan_title: None,
        context: Some(TurnContext {
            current_message: Some(current),
            ..mobile::turn_context()
        }),
    };
    Ok(req)
}

/// Call only after acquiring the same session lease as a desktop submission.
/// No active turn, observer response or retry token grants permission to send.
/// When expanding desktop history, return the submitted prefix for matching
/// the next desktop turn. It cannot echo tool rounds it never received.
pub(in crate::gateway) fn admit(
    ctx: &TenantContext,
    id: &str,
    token: &str,
    expected: Option<&str>,
    previous: Option<TurnCheckpoint>,
    saved: &mut StoredTranscript,
    req: &mut TurnRequest,
) -> Result<Option<Vec<Value>>> {
    let rev = revision(saved)?;
    ensure!(
        !saved
            .native_commits
            .iter()
            .any(|c| c.turn_id.eq_ignore_ascii_case(token)),
        "turn already committed"
    );
    if let Some(base) = ctx.mobile_workspace(id).and_then(|w| w.continuation()) {
        ensure!(
            base.revision.as_deref() == rev && uuid(token),
            "stale phone"
        );
        let cp = previous.context("no hosted session")?;
        ensure!(cp.provider == req.provider, "provider changed");
        match base.after_turn_id.as_deref() {
            Some(turn) => ensure!(stopped_attempt(&cp, saved) == Some(turn), "attempt changed"),
            None => ensure!(blocked(&cp, saved, rev).is_none(), "not ready"),
        }
        let current = req.context.as_mut().context("missing phone message")?;
        // No failed prompt, partial answer, tool dispatch, or resume body.
        // Before the first commit only the pre-turn history can exist.
        let first_attempt = rev.is_none();
        current.history = if !first_attempt {
            saved
                .context
                .take()
                .context("missing hosted history")?
                .history
        } else {
            Vec::new()
        };
        if let Some(prior) = cp.context {
            if first_attempt {
                current.history = prior.history;
            }
            // Keep prior restrictions and account/model pins. Never import a
            // system override, a device binding, a callback or a workspace.
            current.tool_scope = prior.tool_scope;
            current.route = prior.route;
            current.reasoning_effort = prior.reasoning_effort;
            current.allow_account_failover = prior.allow_account_failover;
            current.allow_model_fallback = prior.allow_model_fallback;
            current.retry_recoverable_rate_limits = prior.retry_recoverable_rate_limits;
        }
        return Ok(None);
    }
    let returning = saved.native_commits.last().is_some_and(|c| c.mobile);
    if returning || expected.is_some() {
        ensure!(expected.is_some() && expected == rev, "stale desktop");
    }
    if returning {
        return restore_desktop(
            saved,
            req.context.as_mut().context("missing desktop context")?,
        )
        .map(Some);
    }
    Ok(None)
}

fn plain(message: &Value, role: &str, text: &str) -> bool {
    message["role"] == role && message["content"].as_array().is_some_and(|blocks| {
        matches!(blocks.as_slice(), [only] if only["type"] == "text" && only["text"] == text)
    })
}

/// A returning desktop holds only the visible phone message pairs. Restore
/// the full gateway tool history and retain newer client-side additions.
/// The revision was checked above. Text locates a boundary, not an identity.
fn restore_desktop(saved: &mut StoredTranscript, context: &mut TurnContext) -> Result<Vec<Value>> {
    let n = saved
        .native_commits
        .iter()
        .rev()
        .take_while(|c| c.mobile)
        .count();
    let tail = &saved.turns[saved.turns.len() - n..];
    let mut candidates = context
        .history
        .windows(2 * n)
        .enumerate()
        .filter_map(|(index, rows)| {
            rows.as_chunks::<2>()
                .0
                .iter()
                .zip(tail)
                .all(|(pair, turn)| {
                    plain(&pair[0], "user", &turn.prompt)
                        && plain(&pair[1], "assistant", &turn.response)
                })
                .then_some(index + 2 * n)
        });
    let end = candidates.next().context("unreconciled phone turn")?;
    ensure!(candidates.next().is_none(), "ambiguous desktop boundary");
    let mut history = saved
        .context
        .take()
        .context("missing native history")?
        .history;
    history.extend_from_slice(&context.history[end..]);
    Ok(std::mem::replace(&mut context.history, history))
}
