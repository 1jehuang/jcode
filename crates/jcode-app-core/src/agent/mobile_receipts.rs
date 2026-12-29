//! Display observations shared with the daemon while a turn owns the agent.
//! Scan stored receipts at publication or history replacement, never on a poll.
use super::{Agent, Arc, Role, Session, StdMutex};
use jcode_provider_core::{ServingAuth, SessionApiCost};

#[derive(Clone)]
pub(crate) struct MobileReceipts(Arc<StdMutex<Receipts>>);

struct ObservedModel {
    provider: String,
    selected: String,
    served: String,
    auth: Option<ServingAuth>,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub model: Option<String>,
    pub auth: Option<ServingAuth>,
    pub cost: Option<SessionApiCost>,
}

struct Receipts {
    session: String,
    model: Option<ObservedModel>,
    // Keep zero distinct from no receipt, and omit unrepresentable totals.
    subtotal: Option<u128>,
    partial: bool,
}

impl Receipts {
    fn from_session(session: &Session) -> Self {
        let mut receipts = Self {
            session: session.id.clone(),
            model: None,
            subtotal: None,
            partial: session.has_omitted_response_since(0),
        };
        for msg in session
            .messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
        {
            // Forks copy the parent's transcript, not its spending. A legacy
            // row without a timestamp cannot establish child ownership.
            if session.parent_id.is_some() && msg.timestamp.is_none_or(|t| t < session.created_at) {
                receipts.partial |= msg.timestamp.is_none();
                continue;
            }
            let usage = msg.token_usage.as_ref();
            receipts.record(
                usage.and_then(|u| u.response_cost_nanos()),
                usage.is_some_and(|u| u.response_only),
            );
        }
        receipts
    }

    fn record(&mut self, nanos: Option<u64>, response_only: bool) {
        // Never reprice old counters with the current model or credential.
        // An absent receipt can also mean an unmetered OAuth call.
        self.partial |= nanos.is_none() || response_only;
        if let Some(nanos) = nanos {
            *self.subtotal.get_or_insert(0) += u128::from(nanos);
        }
    }
}

impl MobileReceipts {
    fn new(session: &Session) -> Self {
        Self(Arc::new(StdMutex::new(Receipts::from_session(session))))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Receipts> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn record(&self, nanos: Option<u64>, response_only: bool) {
        self.lock().record(nanos, response_only);
    }

    pub(super) fn clear_model(&self) {
        self.lock().model = None;
    }

    pub(super) fn observe_model(
        &self,
        provider: &str,
        selected: &str,
        served: &str,
        auth: Option<ServingAuth>,
    ) {
        let mut receipts = self.lock();
        // A response may refine a previously accepted transport route.
        let auth = auth.or_else(|| receipts.model.as_ref()?.auth);
        receipts.model =
            jcode_provider_core::display_response_model(served).map(|served| ObservedModel {
                provider: provider.to_owned(),
                selected: selected.to_owned(),
                served: served.to_owned(),
                auth,
            });
    }

    pub(crate) fn snapshot(
        &self,
        session: &str,
        provider: &str,
        selected: &str,
    ) -> Option<Snapshot> {
        let receipts = self.lock();
        if receipts.session != session {
            return None;
        }
        let route = receipts
            .model
            .as_ref()
            .filter(|m| m.provider == provider && m.selected == selected);
        // An overflowing subtotal must be omitted, not capped or reported as free.
        let cost = if let Some(subtotal) = receipts.subtotal
            && let Ok(nanos) = u64::try_from(subtotal)
        {
            Some(SessionApiCost {
                nanos,
                partial: receipts.partial,
            })
        } else {
            None
        };
        Some(Snapshot {
            model: route.map(|m| m.served.clone()),
            auth: route.and_then(|m| m.auth),
            cost,
        })
    }
}

impl Agent {
    pub(crate) fn mobile_receipts(&self) -> MobileReceipts {
        self.mobile_receipts
            .get_or_init(|| MobileReceipts::new(&self.session))
            .clone()
    }

    pub(super) fn reset_mobile_receipts(&self) {
        if let Some(receipts) = self.mobile_receipts.get() {
            let replacement = Receipts::from_session(&self.session);
            *receipts.lock() = replacement;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::StoredTokenUsage;

    fn usage(nanos: Option<u64>) -> StoredTokenUsage {
        serde_json::from_value(serde_json::json!({
            "input_tokens":1000, "output_tokens":11, "metered_cost_nanos":nanos
        }))
        .unwrap()
    }

    fn cost(session: &Session) -> Option<SessionApiCost> {
        MobileReceipts::new(session)
            .snapshot(&session.id, "openai", "alias")
            .unwrap()
            .cost
    }

    #[test]
    fn restored_api_subtotal_sums_only_known_assistant_receipts() {
        let mut session = Session::create_with_id("local_api".into(), None, None);
        session.add_message_ext(Role::User, vec![], None, Some(usage(Some(1000))));
        assert_eq!(cost(&session), None);
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(Some(0))));
        assert_eq!(
            cost(&session),
            Some(SessionApiCost {
                nanos: 0,
                partial: false
            })
        );
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(Some(11))));
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(None)));
        for (partial, unpriced, response_only) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let row = StoredTokenUsage {
                partial,
                unpriced,
                response_only,
                ..usage(Some(22))
            };
            session.add_message_ext(Role::Assistant, vec![], None, Some(row));
        }
        assert_eq!(
            cost(&session),
            Some(SessionApiCost {
                nanos: 33,
                partial: true
            })
        );
        // A fork copies transcript metadata from before this child's birth.
        let mut child = Session::create_with_id("fork".into(), Some(session.id.clone()), None);
        child.inherit_history(&session);
        for msg in &mut child.messages {
            msg.timestamp = Some(child.created_at - chrono::Duration::seconds(1));
        }
        assert_eq!(cost(&child), None);
        child.add_message_ext(Role::Assistant, vec![], None, Some(usage(Some(77))));
        assert_eq!(
            cost(&child),
            Some(SessionApiCost {
                nanos: 77,
                partial: false
            })
        );
        session.add_message_ext(Role::Assistant, vec![], None, Some(usage(Some(u64::MAX))));
        assert_eq!(
            cost(&session),
            None,
            "overflow is not a zero or capped charge"
        );
    }

    #[test]
    fn local_response_model_and_auth_never_follow_a_stale_selection() {
        let session = Session::create_with_id("observed".into(), None, None);
        let receipts = MobileReceipts::new(&session);
        receipts.observe_model("gemini", "alias", "accepted", Some(ServingAuth::ApiKey));
        receipts.observe_model("gemini", "alias", "resolved", None);
        let read = |model| receipts.snapshot(&session.id, "gemini", model).unwrap();
        assert_eq!(read("alias").model.as_deref(), Some("resolved"));
        assert_eq!(read("alias").auth, Some(ServingAuth::ApiKey));
        assert!(read("replacement").model.is_none());
        assert!(read("replacement").auth.is_none());
        assert!(receipts.snapshot("other", "gemini", "alias").is_none());
        receipts.clear_model();
        assert!(read("alias").auth.is_none());
    }
}
