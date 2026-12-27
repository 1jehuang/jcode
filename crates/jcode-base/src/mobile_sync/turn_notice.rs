//! Display-only local turn notices. Never insert these into a Session, the
//! transcript fingerprint, or the real-message upload cursor.
use super::*;
use crate::session::{StoredReplayEvent, StoredReplayEventKind};
use chrono::{DateTime, Utc};
use jcode_provider_core::recovery::{
    HostedCause, TurnStop, hosted_cause, hosted_turn_status, turn_stop,
};

/// An explicit saved selection, not authorization to use another account.
pub fn pinned_hosted_subscription(session: &Session) -> bool {
    !session.allow_account_failover
        && session.has_serverless_route()
        && session
            .model
            .as_deref()
            .is_some_and(|model| !model.trim().is_empty())
        && session
            .route_api_method
            .as_deref()
            .and_then(jcode_provider_core::oauth_account_label)
            .is_some()
}

/// Only the known pre-execution gateway rejection qualifies. A nested quota
/// cause in a terminal error or a generic 429 must not offer account switching.
pub fn is_account_quota_rejection(error: &str) -> bool {
    const CAUSE: &str = "selected serverless account has exhausted its usage quota";
    const PREFIX: &str =
        "turn failed (429 Too Many Requests): turn execution or persistence failed: ";
    let error = error.trim();
    error.strip_prefix(PREFIX).unwrap_or(error) == CAUSE && turn_stop(error).is_none()
}

#[derive(Clone, Copy)]
enum Notice {
    QuotaRejection,
    Quota,
    Hosted { cause: HostedCause, committed: bool },
    HostedOther { status: u16, committed: bool },
    NotReplayable,
    Cancelled,
    RetryBudget,
    Unknown,
    Stopped,
    Enabled,
    VideoPreviewOmitted,
}

impl Notice {
    fn error(error: &str) -> Self {
        if is_account_quota_rejection(error) {
            return Self::QuotaRejection;
        }
        // A cause explains the stop, never overrides an uncertain receipt or
        // authorizes switching accounts. Retain only the shared classification.
        let committed = match turn_stop(error) {
            Some(TurnStop::Unknown) => return Self::Unknown,
            Some(TurnStop::Cancelled) => return Self::Cancelled,
            Some(TurnStop::RetryBudget) => return Self::RetryBudget,
            Some(TurnStop::CommittedWork) => true,
            None => false,
        };
        if let Some(cause) = hosted_cause(error) {
            // An exact legacy pre-work upload refusal carried a no-replay
            // marker. It is the only exception, not a generic HTTP 408.
            Self::Hosted {
                cause,
                committed: committed && cause != HostedCause::UploadTimeout,
            }
        } else if let Some(status) = hosted_turn_status(error) {
            Self::HostedOther { status, committed }
        } else if committed {
            Self::NotReplayable
        } else if jcode_provider_core::is_definitive_usage_exhaustion(error) {
            Self::Quota
        } else {
            Self::Stopped
        }
    }

    fn text(self, pinned: bool) -> String {
        match self {
            Self::Hosted { cause, committed } => {
                let mut text = format!("{}\n{}", cause.summary(), cause.action());
                if committed {
                    text.push_str("\nJcode stopped to avoid repeating work. Check what finished before continuing.");
                }
                return text;
            }
            Self::HostedOther { status, committed } => {
                let advice = if committed {
                    "Jcode stopped to avoid repeating work. Check the chat and workspace before continuing."
                } else {
                    "Check the error on the computer for details before continuing."
                };
                return format!("Hosted turn failed (HTTP {status}).\n{advice}");
            }
            Self::Cancelled => "Turn cancelled.\nCheck what finished before continuing.",
            Self::RetryBudget => "Provider retries exhausted.\nCheck completed tools and provider availability before continuing.",
            Self::QuotaRejection if pinned => {
                "Account quota exhausted.\nFor a pinned login, send /model auto-account to allow switching among approved accounts for this chat, or choose a login with /model on the computer."
            }
            Self::QuotaRejection | Self::Quota => {
                "Account quota exhausted.\nChoose a login with /model on the computer, or wait for quota to reset."
            }
            Self::NotReplayable => {
                "Jcode stopped to avoid repeating work.\nCheck the chat and workspace on the computer before continuing."
            }
            Self::Unknown => {
                "Turn outcome unknown. Work may have run.\nCheck the chat and workspace on the computer before continuing."
            }
            Self::Stopped => "Turn stopped.\nCheck the session on the computer for details.",
            Self::Enabled => AUTO_ACCOUNT_ENABLED,
            Self::VideoPreviewOmitted => crate::message::video::PREVIEW_OMITTED,
        }.to_owned()
    }
}

// Only timestamps, an index and fixed copy survive journal replay. Observe the
// real wire rows, not raw stored roles: hidden reminders are not new turns.
#[derive(Clone, Copy, Default)]
pub(super) struct Tail {
    visible: Option<(usize, DateTime<Utc>)>,
    notice: Option<(DateTime<Utc>, Notice)>,
    pub pinned: bool,
}

impl Tail {
    pub(super) fn observe(&mut self, row: &WireMessage, timestamp: Option<DateTime<Utc>>) {
        if row.role == "user" || self.visible.is_some() {
            self.visible = timestamp.map(|at| (row.seq, at));
        }
    }

    pub(super) fn replay(&mut self, events: &[StoredReplayEvent]) {
        for event in events.iter().rev() {
            let StoredReplayEventKind::DisplayMessage {
                role,
                title,
                content,
            } = &event.kind
            else {
                continue;
            };
            let notice = match role.as_str() {
                "error" => Notice::error(content),
                "system" if title.is_none() && content == AUTO_ACCOUNT_ENABLED => Notice::Enabled,
                "system"
                    if title.is_none() && content == crate::message::video::PREVIEW_OMITTED =>
                {
                    Notice::VideoPreviewOmitted
                }
                _ => continue,
            };
            self.notice = Some((event.timestamp, notice));
            break;
        }
    }

    /// Upsert a single provisional row after the latest visible turn. An
    /// ordinary reply or retry occupies that exact slot without renumbering.
    pub(super) fn project(
        self,
        messages: &mut Vec<WireMessage>,
        uploaded: usize,
        progress: &SessionProgress,
    ) -> Option<(usize, u64)> {
        let old = progress
            .turn_notice
            .filter(|(seq, _)| *seq <= progress.uploaded);
        let mut next = None;
        if let Some((last, activity)) = self.visible
            && let Some((at, notice)) = self.notice
            && at > activity
        {
            // Keep the slot stable if only hidden records have appeared.
            let seq = old
                .map(|(seq, _)| seq)
                .filter(|&seq| last < seq && seq <= uploaded)
                .unwrap_or(uploaded);
            let row = system(seq, notice.text(self.pinned), Some(at));
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            row.hash(&mut hash);
            next = Some((seq, hash.finish()));
            if next == old {
                return next;
            }
            messages.push(row);
        }
        // A hidden record can take the old slot before the next visible
        // message. Clear only that orphan, never overwrite a real replacement.
        if let Some((seq, _)) = old
            && let Err(index) = messages.binary_search_by_key(&seq, |m| m.seq)
        {
            messages.insert(index, system(seq, String::new(), None));
        }
        next
    }
}

fn system(seq: usize, text: String, at: Option<DateTime<Utc>>) -> WireMessage {
    WireMessage {
        seq,
        role: "system",
        text,
        display_text: None,
        tool_calls: Vec::new(),
        tool_results: Vec::new(),
        images: Vec::new(),
        created_at: at.map(|time| time.to_rfc3339()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_latest_failure_after_visible_activity_occupies_a_slot() {
        let mut session = Session::create_with_id("coalesced-retry".into(), None, None);
        let prompt = || ContentBlock::Text {
            text: "prompt".into(),
            cache_control: None,
        };
        let project = |session: &Session, progress: &SessionProgress| {
            let mut rendered = incremental_cache::render(session, progress);
            rendered.tail.replay(&session.replay_events);
            let uploaded = session.messages.len();
            let turn_notice = rendered
                .tail
                .project(&mut rendered.messages, uploaded, progress);
            (
                rendered.messages,
                SessionProgress {
                    wire_version: WIRE_VERSION,
                    fingerprint: Some(rendered.wire.finish()),
                    uploaded,
                    turn_notice,
                    ..Default::default()
                },
            )
        };
        session.record_replay_display_message("error", None, "orphan");
        assert!(project(&session, &SessionProgress::default()).0.is_empty());
        session.add_message(Role::User, vec![prompt()]);
        let start = session.replay_events[0].timestamp;
        session.messages[0].timestamp = Some(start);
        let (rows, ack) = project(&session, &SessionProgress::default());
        assert_eq!(rows.len(), 1, "a timestamp tie is not a later failure");
        session.record_replay_display_message("error", None, "quota exhausted");
        session.replay_events[1].timestamp = start + chrono::Duration::seconds(1);
        let (rows, ack) = project(&session, &ack);
        assert_eq!(rows[0].seq, 1);
        session.add_message(Role::User, vec![prompt()]);
        session.messages[1].timestamp = Some(start + chrono::Duration::seconds(2));
        session.record_replay_display_message("error", None, "arbitrary PRIVATE failure");
        session.replay_events[2].timestamp = start + chrono::Duration::seconds(3);
        let (rows, _) = project(&session, &ack);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[1].seq, 2);
        assert_eq!(rows[1].text, Notice::Stopped.text(false));
    }

    #[test]
    fn committed_causes_explain_the_stop_without_offering_failover() {
        use jcode_provider_core::recovery::HOSTED_LOGIN_REJECTED;

        for (detail, clue) in [
            (
                "selected serverless account has exhausted its usage quota",
                "quota",
            ),
            (HOSTED_LOGIN_REJECTED, "/login"),
            (
                "The model provider rate limited the request (HTTP 429). Check the provider's usage limits and reset time.",
                "limit",
            ),
            (
                "This turn lost access to the model on your device. Check the conversation and workspace for completed work before continuing. Reconnect that device and check /model. If this recurs, update Jcode on that device.",
                "Reconnect",
            ),
        ] {
            let error = format!(
                "turn failed (409 Conflict): turn execution or persistence failed: hosted turn not replayable: {detail}"
            );
            let text = Notice::error(&error).text(true);
            assert!(text.contains(clue), "{text}");
            assert!(text.contains("repeat"));
            assert!(!text.contains("auto-account"));
            assert_eq!(
                Notice::error(&format!("{error} PRIVATE")).text(true),
                Notice::HostedOther {
                    status: 409,
                    committed: true
                }
                .text(false)
            );
        }
    }

    #[test]
    fn hosted_fallback_discloses_only_outer_status_and_respects_unsent_receipts() {
        let text =
            Notice::error("turn failed (502 Bad Gateway): PRIVATE 401 failed /secret").text(false);
        assert!(text.contains("HTTP 502"));
        for private in ["PRIVATE", "401", "secret", "repeat"] {
            assert!(!text.contains(private));
        }
        let legacy = concat!(
            "hosted turn not replayable: 408 Request Timeout: body read timeout. ",
            "Your message did not fully reach the gateway, likely because the network connection dropped. ",
            "It was not resent, so send it again once you are back online."
        );
        let text = Notice::error(legacy).text(true);
        assert!(text.contains("wasn't sent") && !text.contains("repeat"));
        let quoted = Notice::error(&format!("hosted turn outcome unknown: {legacy}")).text(true);
        assert!(!quoted.contains("wasn't sent") && quoted.contains("unknown"));
    }

    #[test]
    fn admission_advice_does_not_imply_work_ran_or_offer_failover() {
        use jcode_provider_core::recovery::{HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE};

        for detail in [HOSTED_ACCOUNT_COOLDOWN, HOSTED_POOL_UNAVAILABLE] {
            let error = format!(
                "turn failed (409 Conflict): turn execution or persistence failed: {detail}"
            );
            let cause = hosted_cause(&error).unwrap();
            assert_eq!(
                Notice::error(&error).text(true),
                format!("{}\n{}", cause.summary(), cause.action())
            );
        }
    }

    #[test]
    fn unknown_outcome_overrides_cause_and_pinned_account_advice() {
        for detail in [
            "selected serverless account has exhausted its usage quota",
            jcode_provider_core::recovery::HOSTED_LOGIN_REJECTED,
            "PRIVATE usage_limit_reached",
        ] {
            for error in [
                format!("hosted turn outcome unknown: hosted turn not replayable: {detail}"),
                format!("hosted turn not replayable: {detail}: tool outcome unknown: PRIVATE"),
            ] {
                assert_eq!(
                    Notice::error(&error).text(true),
                    Notice::Unknown.text(false)
                );
            }
        }
    }

    #[test]
    fn auto_account_hint_requires_the_pinned_subscription_and_precise_rejection() {
        let mut session = Session::create_with_id("route-gates".into(), None, None);
        session.runtime = None;
        session.provider_key = None;
        session.model = Some("test-model".into());
        session.route_api_method = Some("openai-oauth@work".into());
        assert!(!pinned_hosted_subscription(&session));
        session.provider_key = Some("serverless".into());
        assert!(pinned_hosted_subscription(&session));
        session.allow_account_failover = true;
        assert!(!pinned_hosted_subscription(&session));
        session.allow_account_failover = false;
        for route in [
            None,
            Some("openai-oauth"),
            Some("openai-api@work"),
            Some("claude-oauth@"),
        ] {
            session.route_api_method = route.map(str::to_string);
            assert!(!pinned_hosted_subscription(&session));
        }
        session.route_api_method = Some("claude-oauth@work".into());
        session.model = None;
        assert!(!pinned_hosted_subscription(&session));

        let quota = "selected serverless account has exhausted its usage quota";
        assert!(is_account_quota_rejection(quota));
        assert!(!Notice::error(quota).text(false).contains("auto-account"));
        for other in [
            format!("turn failed (409 Conflict): hosted turn not replayable: {quota}"),
            format!("hosted turn outcome unknown: {quota}"),
            format!("provider returned {quota}"),
            "turn failed (429 Too Many Requests)".into(),
            "usage_limit_reached".into(),
        ] {
            assert!(!is_account_quota_rejection(&other));
            assert!(!Notice::error(&other).text(true).contains("auto-account"));
        }
    }
}
