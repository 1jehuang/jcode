//! A startup attempt survives cancelled connect futures without resolving a label twice.
use super::*;
use crate::auth::account_selectors::StartupAccountRequest;
use anyhow::{Context, ensure};

#[cfg(test)]
#[path = "startup_accounts_tests.rs"]
mod tests;

#[derive(Debug)]
struct Rejected(String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for Rejected {}

pub struct StartupAccounts {
    selectors: Vec<String>,
    model: Option<String>,
    attempt: std::sync::Mutex<Attempt>,
}
#[derive(Default)]
struct Attempt {
    request: Option<StartupAccountRequest>,
    sent: bool,
}
impl StartupAccounts {
    pub fn is_rejected(error: &anyhow::Error) -> bool {
        error.downcast_ref::<Rejected>().is_some()
    }

    pub fn new(selectors: Vec<String>, model: Option<String>) -> Self {
        Self {
            selectors,
            model,
            attempt: Default::default(),
        }
    }
    fn request(&self, client: &str, target: Option<&str>) -> (StartupAccountRequest, bool) {
        let mut state = self
            .attempt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let request = state
            .request
            .get_or_insert_with(|| StartupAccountRequest {
                attempt: format!("{:032x}", rand::random::<u128>()),
                client_instance_id: client.into(),
                target_session_id: target.map(str::to_string),
                selectors: self.selectors.clone(),
                model: self.model.clone(),
            })
            .clone();
        let resume = state.sent;
        // A dropped write future cannot tell whether the host received it.
        state.sent = true;
        (request, resume)
    }
}

impl RemoteConnection {
    fn startup_control_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.remember_control_done(id);
        id
    }

    fn buffer_bootstrap_event(&mut self, event: ServerEvent, bytes: &mut usize) -> Result<()> {
        *bytes = bytes.saturating_add(serde_json::to_vec(&event)?.len());
        ensure!(
            *bytes <= MAX_REMOTE_PROTOCOL_FRAME_BYTES,
            Rejected("Startup account bootstrap exceeded the protocol buffer limit".into())
        );
        self.deferred_events.push_back(event);
        Ok(())
    }

    async fn startup_response(
        &mut self,
        id: u64,
        bootstrap_ids: &[u64],
        bytes: &mut usize,
    ) -> Result<ServerEvent> {
        tokio::time::timeout(Duration::from_secs(600), async {
            loop {
                match self.next_wire_event().await {
                    RemoteRead::Event(ServerEvent::Error {
                        id: failed,
                        message,
                        ..
                    }) if failed == id || bootstrap_ids.contains(&failed) => {
                        anyhow::bail!(Rejected(format!(
                            "Startup account selection failed: {message}"
                        )))
                    }
                    RemoteRead::Event(
                        event @ ServerEvent::RuntimeCommandResult { id: result, .. },
                    ) if result == id => return Ok(event),
                    RemoteRead::Event(event @ ServerEvent::History { id: result, .. })
                        if result == id =>
                    {
                        return Ok(event);
                    }
                    RemoteRead::Event(event) => self.buffer_bootstrap_event(event, bytes)?,
                    RemoteRead::Disconnected(reason) => {
                        anyhow::bail!("Disconnected during startup account selection: {reason:?}")
                    }
                }
            }
        })
        .await
        .context("Startup account selection timed out")?
    }

    pub(super) async fn capture_startup_accounts(
        &mut self,
        startup: &StartupAccounts,
        target: Option<&str>,
    ) -> Result<(StartupAccountRequest, Option<String>, usize)> {
        let client = self
            .client_instance_id
            .as_deref()
            .context("Startup accounts require a client identity")?;
        let (request, resume) = startup.request(client, target);
        ensure!(
            request.client_instance_id == client,
            Rejected("Startup account client identity changed".into())
        );
        let id = self.startup_control_id();
        self.send_request(Request::RuntimeCommand {
            id,
            command: "ssh_account".into(),
            args: vec![
                if resume {
                    "startup-resume"
                } else {
                    "startup-capture"
                }
                .into(),
                serde_json::to_string(&request)?,
            ],
        })
        .await?;
        let mut bytes = 0;
        let result = self.startup_response(id, &[], &mut bytes).await?;
        let ServerEvent::RuntimeCommandResult { command, data, .. } = result else {
            anyhow::bail!(Rejected(
                "Runtime did not acknowledge startup account capture".into()
            ))
        };
        ensure!(
            command == "ssh_account"
                && data["startup_account"]["attempt"].as_str() == Some(request.attempt.as_str()),
            Rejected("Runtime returned an unrelated startup account receipt".into())
        );
        let session = match &data["startup_account"]["session_id"] {
            serde_json::Value::Null if request.target_session_id.is_none() => None,
            serde_json::Value::String(value) if !value.is_empty() => Some(value.clone()),
            _ => anyhow::bail!(Rejected(
                "Runtime returned an invalid startup session receipt".into()
            )),
        };
        Ok((request, session, bytes))
    }

    pub(super) async fn finish_startup_accounts(
        &mut self,
        request: &StartupAccountRequest,
        expected: Option<&str>,
        subscribe: u64,
        history: u64,
        mut bytes: usize,
    ) -> Result<()> {
        let initial = self
            .startup_response(history, &[subscribe], &mut bytes)
            .await?;
        let ServerEvent::History { session_id, .. } = initial else {
            anyhow::bail!(Rejected(
                "Runtime did not attach the startup session".into()
            ))
        };
        ensure!(
            !session_id.is_empty() && expected.is_none_or(|expected| expected == session_id),
            Rejected("Runtime attached a different startup session".into())
        );
        self.deferred_events.retain(|event| !matches!(event, ServerEvent::History { id, .. } if *id == subscribe || *id == history));
        let apply = self.startup_control_id();
        self.send_request(Request::RuntimeCommand {
            id: apply,
            command: "ssh_account".into(),
            args: vec!["startup-apply".into(), request.attempt.clone()],
        })
        .await?;
        let result = self
            .startup_response(apply, &[subscribe, history], &mut bytes)
            .await?;
        let ServerEvent::RuntimeCommandResult { command, data, .. } = result else {
            anyhow::bail!(Rejected(
                "Runtime did not confirm startup account selection".into()
            ))
        };
        ensure!(
            command == "ssh_account"
                && data["startup_account"]["attempt"].as_str() == Some(request.attempt.as_str())
                && data["startup_account"]["session_id"].as_str() == Some(session_id.as_str())
                && data["startup_account"]["applied"] == true,
            Rejected("Runtime returned an invalid startup account confirmation".into())
        );
        let snapshot: crate::provider::account_routes::AccountWindowSnapshot =
            serde_json::from_value(data["account_window"].clone()).map_err(|error| {
                Rejected(format!("Runtime omitted startup account metadata: {error}"))
            })?;
        ensure!(
            snapshot.session_id == session_id,
            Rejected("Startup account metadata belongs to another session".into())
        );
        // The pre-selection History was only an attachment proof. Publish a fresh
        // complete History, preserving all unrelated events in their wire order.
        let refreshed = self.startup_control_id();
        self.send_request(Request::GetHistory { id: refreshed })
            .await?;
        let event = self
            .startup_response(refreshed, &[subscribe, history, apply], &mut bytes)
            .await?;
        ensure!(
            matches!(&event, ServerEvent::History { session_id: actual, .. } if actual == &session_id),
            Rejected("Runtime refreshed a different startup session".into())
        );
        self.buffer_bootstrap_event(event, &mut bytes)?;
        self.session_id = Some(session_id);
        Ok(())
    }
}
