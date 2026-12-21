//! Display-only attribution for accepted coordinator requests. A live snapshot
//! is replaceable, but a stream must not lose account rotations between ticks.
use super::{LiveTurnProgress, cancellation::current_progress};
use jcode_provider_core::VaultAccountRoute;
use std::collections::VecDeque;

/// Never relay a provider diagnostic, URL, credential or terminal control as a
/// model name. Reject rather than truncate an identifier into a different ID.
pub fn valid_served_model(model: &str) -> bool {
    model.len() <= 256
        && model.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:/+".contains(&b))
        && !["unknown", "worker", "serverless"].iter().any(|name| model.eq_ignore_ascii_case(name))
        && !model.contains("//")
        && !model.starts_with("sk-")
        && !model.starts_with("sess-")
        && !model.starts_with("eyJ")
        // A signed tenant grant is also printable ASCII, but is never a model.
        && !model.rsplit_once('.').is_some_and(|(payload, sig)| {
            payload.contains(':') && sig.len() == 64 && sig.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

const MAX_PENDING_IDENTITIES: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct ServingIdentity {
    seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    served_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    served_model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServingUpdates {
    generation: u64,
    // Private session coverage and selection policy never go on the wire.
    pub(super) session: Option<Box<super::session_cost::Session>>,
    // None for ordinary POST/poll turns, which need only the snapshot.
    pub(super) pending: Option<VecDeque<ServingIdentity>>,
}

impl LiveTurnProgress {
    fn set_serving(&mut self, account: Option<&str>, model: Option<&str>) {
        if self.served_account.as_deref() == account && self.served_model.as_deref() == model {
            return;
        }
        self.served_account = account.map(str::to_owned);
        self.served_model = model.map(str::to_owned);
        self.seq += 1;
        if let Some(queue) = &mut self.serving_updates.pending {
            // A response can refine the model before its account has even
            // been flushed. Coalesce that refinement, never A -> B -> A.
            if queue
                .back()
                .is_some_and(|last| last.served_account == self.served_account)
            {
                queue.pop_back();
            }
            if queue.len() == MAX_PENDING_IDENTITIES {
                queue.pop_front();
            }
            queue.push_back(ServingIdentity {
                seq: self.seq,
                served_account: self.served_account.clone(),
                served_model: self.served_model.clone(),
            });
        }
    }
}

/// Bind only after native preflight accepts this inference. Worker tasks do
/// not inherit this turn's progress. The stream itself can be polled elsewhere,
/// but an older stream cannot overwrite a newer serving identity, even A/B/A.
pub fn live_serving_reporter(
    route: Option<&VaultAccountRoute>,
    model: Option<&str>,
) -> Option<impl Fn(&str) + Send + Sync + 'static + use<>> {
    let progress = current_progress()?;
    let account = route.map(|r| r.account_key.clone());
    let generation = progress.update(|p| {
        p.serving_updates.generation += 1;
        p.set_serving(account.as_deref(), model.filter(|m| valid_served_model(m)));
        p.serving_updates.generation
    });
    Some(move |model: &str| {
        if !valid_served_model(model) {
            return;
        }
        progress.update(|p| {
            if p.serving_updates.generation == generation {
                p.set_serving(account.as_deref(), Some(model));
            }
        });
    })
}

/// Account-only executors can still report without inventing a model.
pub fn report_live_served_account(route: &VaultAccountRoute) {
    // The initial report is synchronous. There is no response model callback to retain.
    drop(live_serving_reporter(Some(route), None));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::cancellation::{TurnCancellations, with_live_progress};
    use std::sync::Arc;

    #[test]
    fn served_model_is_an_id_not_a_diagnostic_or_credential() {
        for valid in [
            "gpt-6.3-astra",
            "claude-sonnet-4-6",
            "ft:org/model_1+v2",
            &"a".repeat(256),
        ] {
            assert!(valid_served_model(valid), "{valid}");
        }
        for invalid in [
            "",
            " ",
            "model\n",
            "gpt\x1b[31m",
            "unknown",
            "Serverless",
            "worker",
            "openai-oauth@private:gpt",
            "https://private",
            "sk-test",
            "eyJexample.jwt",
            "not a model",
            "model\u{202e}id",
            &"a".repeat(257),
            &format!("tenant:openai:123.{}", "f".repeat(64)),
        ] {
            assert!(!valid_served_model(invalid), "{invalid:?}");
        }
        let old: LiveTurnProgress =
            serde_json::from_str(r#"{"served_account":"openai-api"}"#).unwrap();
        assert!(old.served_model.is_none());
        assert_eq!(
            serde_json::to_value(old).unwrap(),
            serde_json::json!({"served_account":"openai-api", "seq":0})
        );
    }

    #[tokio::test]
    async fn model_only_progress_is_scoped_to_the_accepted_inference() {
        let registry = Arc::new(TurnCancellations::default());
        let active = registry.register("a", "s", "t").unwrap();
        let _other = registry.register("b", "s", "t").unwrap();
        let old = with_live_progress(active.progress.clone(), async {
            let old = live_serving_reporter(None, Some("model-a")).unwrap();
            let current = live_serving_reporter(None, Some("model-b")).unwrap();
            tokio::spawn(async move {
                assert!(live_serving_reporter(None, Some("worker-model")).is_none());
                current("response-b");
                current("invalid\nmodel");
            })
            .await
            .unwrap();
            old
        })
        .await;
        old("stale-response-a");
        let p = registry.progress("a", "s", "t").unwrap();
        assert_eq!(p.served_model.as_deref(), Some("response-b"));
        assert_eq!(p.seq, 3);
        assert!(p.served_account.is_none() && !p.observed_work());
        assert!(
            registry
                .admin_progress("a", "s")
                .unwrap()
                .served_model
                .is_none()
        );
        assert!(
            registry
                .progress("b", "s", "t")
                .unwrap()
                .served_model
                .is_none()
        );
    }

    #[test]
    fn queued_rotations_are_bounded_and_never_serialized() {
        let mut p = LiveTurnProgress::default();
        p.serving_updates.pending = Some(Default::default());
        for n in 0..=MAX_PENDING_IDENTITIES {
            p.set_serving(Some(&format!("openai:a{n}")), Some("gpt"));
        }
        let queue = p.serving_updates.pending.as_ref().unwrap();
        assert_eq!(queue.len(), MAX_PENDING_IDENTITIES);
        assert_eq!(queue.front().unwrap().seq, 2);
        assert_eq!(queue.back().unwrap().seq, p.seq);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({
                "served_model":"gpt", "served_account": p.served_account, "seq": p.seq,
            })
        );
    }
}
