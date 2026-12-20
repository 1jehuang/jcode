//! Display-only local turn notices. Never insert these into a Session, the
//! transcript fingerprint, or the real-message upload cursor.
use super::*;
use crate::session::{StoredReplayEvent, StoredReplayEventKind};
use chrono::{DateTime, Utc};
use jcode_provider_core::recovery::{TurnStop, turn_stop};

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
    NotReplayable,
    Unknown,
    Stopped,
    Enabled,
}

impl Notice {
    fn error(error: &str) -> Self {
        if is_account_quota_rejection(error) {
            return Self::QuotaRejection;
        }
        match turn_stop(error) {
            Some(TurnStop::CommittedWork) => Self::NotReplayable,
            Some(TurnStop::Unknown) => Self::Unknown,
            None if jcode_provider_core::is_definitive_usage_exhaustion(error) => Self::Quota,
            _ => Self::Stopped,
        }
    }

    fn text(self, pinned: bool) -> &'static str {
        match self {
            Self::QuotaRejection if pinned => {
                "Account quota exhausted.\nFor a pinned login, send /model auto-account to allow switching among approved accounts for this chat, or choose a login with /model on the computer."
            }
            Self::QuotaRejection | Self::Quota => {
                "Account quota exhausted.\nChoose a login with /model on the computer, or wait for quota to reset."
            }
            Self::NotReplayable => {
                "This turn cannot be replayed.\nCheck the session on the computer."
            }
            Self::Unknown => {
                "Turn outcome unknown.\nCheck the session on the computer before continuing."
            }
            Self::Stopped => "Turn stopped.\nCheck the session on the computer for details.",
            Self::Enabled => AUTO_ACCOUNT_ENABLED,
        }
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
            messages.insert(index, system(seq, "", None));
        }
        next
    }
}

fn system(seq: usize, text: &'static str, at: Option<DateTime<Utc>>) -> WireMessage {
    WireMessage {
        seq,
        role: "system",
        text: text.into(),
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
