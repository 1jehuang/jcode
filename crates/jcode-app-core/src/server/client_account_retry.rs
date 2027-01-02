//! A TUI account retry is two requests: SetRoute, then the original Message.
//! The daemon already saved the input before it learned the account was spent.
//! Only reuse it for this connection's automatic retry or accepted fallback
//! offer, never for ordinary repeated prompts or recycled request IDs.
use super::{Agent, ProcessingMessage};
use crate::provider::RouteSelection;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct AccountRetry {
    previous: Option<oneshot::Receiver<Receipt>>,
    target: Option<RouteSelection>,
}

struct Receipt {
    input: [u8; 32],
    session: String,
    tail: String,
    generation: u64,
}

pub(super) struct Attempt {
    input: [u8; 32],
    receipt: oneshot::Sender<Receipt>,
    pub(super) reuse: bool,
}

// Include attachment order, MIME types, skill and reminder. Don't hold a second
// copy of the prompt or potentially large base64 attachments between turns.
fn fingerprint(message: &ProcessingMessage) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update([u8::from(message.jarvis_voice)]);
    let mut field = |s: &str| {
        hash.update((s.len() as u64).to_be_bytes());
        hash.update(s);
    };
    field(&message.content);
    field(message.system_reminder.as_deref().unwrap_or(""));
    field(message.active_skill.as_deref().unwrap_or(""));
    for (mime, data) in &message.images {
        field(mime);
        field(data);
    }
    hash.finalize().into()
}

impl AccountRetry {
    pub(super) fn select(&mut self, selection: &RouteSelection, retry_failed_input: bool) {
        if retry_failed_input && self.target.is_none() {
            self.target = Some(selection.clone());
        } else {
            *self = Self::default();
        }
    }

    /// Called with the turn reservation held, before the new input is appended.
    pub(super) fn begin(
        &mut self,
        agent: &Agent,
        message: &ProcessingMessage,
    ) -> anyhow::Result<Option<Attempt>> {
        let prior = std::mem::take(self);
        if message.server_failover
            || agent.provider_name() != "serverless"
            || (message.content.trim().is_empty() && message.images.is_empty())
        {
            return Ok(None);
        }
        let input = fingerprint(message);
        let mut reuse = false;
        if let (Some(target), Some(mut receiver)) = (prior.target, prior.previous)
            && let Ok(saved) = receiver.try_recv()
            && input == saved.input
            && saved.session == agent.session_id()
        {
            anyhow::ensure!(
                agent
                    .session_for_split()
                    .messages
                    .last()
                    .is_some_and(|m| m.id == saved.tail)
                    && agent.provider_model_selection_generation()
                        == saved.generation.saturating_add(1)
                    && agent.provider_model() == target.model
                    && agent.session_route_api_method().as_deref()
                        == Some(target.api_method.as_str()),
                "Session or account changed before the retry. Check the conversation before resending."
            );
            reuse = true;
        }
        let (receipt, receiver) = oneshot::channel();
        self.previous = Some(receiver);
        Ok(Some(Attempt {
            input,
            receipt,
            reuse,
        }))
    }
}

impl Attempt {
    /// Publish before the terminal error. A committed turn or a partial answer
    /// cannot become a reusable input, even if its error also mentions quota.
    /// Return true only if the submitting connection can still take the receipt.
    pub(super) fn failed(self, agent: &Agent, start: usize, error: &str) -> bool {
        if !super::super::turn_failover::error_wants_failover(error) {
            return false;
        }
        let session = agent.session_for_split();
        let Some(added) = session.messages.get(start..) else {
            return false;
        };
        if self.reuse != added.is_empty()
            || added.iter().any(|m| m.role != crate::message::Role::User)
            || agent.last_message_role() != Some(crate::message::Role::User)
        {
            return false;
        }
        session.messages.last().is_some_and(|tail| {
            self.receipt
                .send(Receipt {
                    input: self.input,
                    session: session.id.clone(),
                    tail: tail.id.clone(),
                    generation: agent.provider_model_selection_generation(),
                })
                .is_ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serverless_client::{
        SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_TENANT_ENV, SERVERLESS_URL_ENV,
        SERVERLESS_VAULT_KEYS_ENV, ServerlessGatewayProvider,
    };
    use jcode_env::EnvVarGuard;
    use std::sync::Arc;

    fn request() -> ProcessingMessage {
        ProcessingMessage {
            prepared_agent: None,
            success_status: "ready",
            inline_html: false,
            jarvis_voice: false,
            id: 10,
            content: "inspect this image".into(),
            images: vec![("image/png".into(), "YWJj".into())],
            system_reminder: Some("remember".into()),
            active_skill: None,
            pending_check: None,
            server_failover: false,
        }
    }

    #[test]
    fn retry_identity_includes_more_than_text_but_not_request_id() {
        let mut next = request();
        let original = fingerprint(&next);
        next.id += 1;
        assert_eq!(original, fingerprint(&next));
        next.images[0].1.push('a');
        assert_ne!(original, fingerprint(&next));
        next = request();
        next.system_reminder = None;
        assert_ne!(original, fingerprint(&next));
        next = request();
        next.active_skill = Some("new".into());
        assert_ne!(original, fingerprint(&next));
        next = request();
        next.jarvis_voice = true;
        assert_ne!(original, fingerprint(&next));
    }

    #[tokio::test]
    async fn failed_input_reuse_requires_automatic_or_explicit_retry() -> anyhow::Result<()> {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
        let _env = [
            EnvVarGuard::set(SERVERLESS_URL_ENV, "http://127.0.0.1:1"),
            EnvVarGuard::set(SERVERLESS_TENANT_ENV, "test-retry"),
            EnvVarGuard::set(SERVERLESS_GRANT_ENV, "test-grant"),
            EnvVarGuard::set(SERVERLESS_PROVIDER_ENV, "openai"),
            EnvVarGuard::set(SERVERLESS_VAULT_KEYS_ENV, "openai:backup"),
        ];
        let route = RouteSelection {
            model: "gpt-6.3-astra".into(),
            api_method: "openai-oauth@backup".into(),
            runtime_key: jcode_provider_core::RuntimeKey::OpenAIOAuth,
            provider_label: "OpenAI".into(),
            detail: String::new(),
        };
        let mut agent = Agent::new(
            Arc::new(ServerlessGatewayProvider::from_env()?),
            crate::tool::Registry::empty(),
        );
        let msg = request();
        for case in [
            "automatic",
            "manual",
            "manual_retry",
            "unrelated",
            "stale",
            "partial",
            "committed",
            "denied",
        ] {
            let mut state = AccountRetry::default();
            agent.set_model("openai-oauth@gone:gpt-6.3-astra")?;
            let start = agent.message_count();
            let attempt = state.begin(&agent, &msg)?.unwrap();
            assert!(!attempt.reuse);
            agent.append_user_context_message(&msg.content, msg.images.clone())?;
            if case == "partial" {
                agent.add_message(
                    crate::message::Role::Assistant,
                    crate::message::Message::assistant_text("answer").content,
                );
            }
            let error = if case == "committed" {
                "hosted turn not replayable: HTTP 429 usage_limit_reached"
            } else {
                "HTTP 429 usage_limit_reached"
            };
            assert_eq!(
                attempt.failed(&agent, start, error),
                !matches!(case, "committed" | "partial")
            );
            state.select(&route, case != "manual");
            if matches!(case, "manual" | "manual_retry") {
                agent.set_route_selection(&route)?;
                assert!(!agent.session_for_split().allow_account_failover);
            } else if case != "denied" {
                agent.set_inherited_model(&route.routed_model_spec(), Some(&route.api_method))?;
            }
            if case == "stale" {
                agent.append_user_context_message("newer request", vec![])?;
            }
            let mut next = request();
            if case == "unrelated" {
                next.content.push('!');
            }
            let retry = state.begin(&agent, &next);
            if matches!(case, "stale" | "denied") {
                assert!(retry.is_err());
            } else {
                assert_eq!(
                    retry?.unwrap().reuse,
                    matches!(case, "automatic" | "manual_retry"),
                    "{case}"
                );
            }
            assert!(!state.begin(&agent, &msg)?.unwrap().reuse);
        }
        Ok(())
    }
}
