use super::{RemoteConnection, RemoteRead};
use crate::protocol::{Request, ServerEvent};
use anyhow::Result;

impl RemoteConnection {
    /// Cycle the active model on the server. `persist_default` asks the
    /// server to also save the confirmed model as its config default
    /// (user-initiated cycling only).
    pub async fn cycle_model(&mut self, direction: i8, persist_default: bool) -> Result<()> {
        let request = Request::CycleModel {
            id: self.next_request_id,
            direction,
            persist_default,
        };
        self.next_request_id += 1;
        self.send_request(request).await
    }

    /// Trigger a background refresh of available models on the server.
    pub async fn refresh_models(&mut self) -> Result<()> {
        let request = Request::RefreshModels {
            id: self.next_request_id,
        };
        self.next_request_id += 1;
        self.send_request(request).await
    }

    /// Set the active model on the server. `persist_default` asks the server
    /// to also save the confirmed model as its config default (user-initiated
    /// switches only; failover/auth switches pass false).
    pub async fn set_model(&mut self, model: &str, persist_default: bool) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::SetModel {
            id,
            model: model.to_string(),
            persist_default,
        };
        self.next_request_id += 1;
        self.send_request(request).await?;
        Ok(id)
    }

    /// A successful write does not imply the session accepted --model. The
    /// server may even defer that mutation while a resumed agent is busy.
    /// Fail closed before dispatching any startup work on a different route.
    pub(crate) async fn confirm_initial_model(&mut self, model: &str) -> Result<()> {
        // persist_default=false: a CLI --model pin is a startup override for
        // this session, not a user-initiated switch. Pool launches share the
        // server with other sessions, so persisting here would let one
        // temporary launch rewrite the saved default for every later session,
        // diverging from the non-pool startup path.
        let request = self.set_model(model, false).await?;
        let mut events = std::collections::VecDeque::new();
        loop {
            let event = match self.next_event().await {
                RemoteRead::Event(event) => event,
                RemoteRead::Disconnected(reason) => {
                    anyhow::bail!("Disconnected before confirming --model '{model}': {reason:?}")
                }
            };
            let confirmed = match &event {
                ServerEvent::ModelChanged {
                    id,
                    error: Some(error),
                    ..
                }
                | ServerEvent::Error {
                    id, message: error, ..
                } if *id == request => {
                    anyhow::bail!("Failed to select --model '{model}': {error}")
                }
                ServerEvent::ModelChanged {
                    id, error: None, ..
                } => *id == request,
                _ => false,
            };
            // Replay through normal event handling, including the matching
            // ModelChanged, rather than dropping history or unscoped updates.
            events.push_back(Box::new(event));
            if confirmed {
                self.bootstrap_events = events;
                return Ok(());
            }
            anyhow::ensure!(
                events.len() < 1024,
                "Too many events before confirming --model '{model}'"
            );
        }
    }

    pub async fn set_route_selection(
        &mut self,
        selection: crate::provider::RouteSelection,
        persist_default: bool,
    ) -> Result<u64> {
        self.set_route_selection_with_retry(selection, persist_default, false, false)
            .await
    }

    pub(in crate::tui) async fn set_route_selection_with_retry(
        &mut self,
        selection: crate::provider::RouteSelection,
        persist_default: bool,
        retry_failed_input: bool,
        explicit_default: bool,
    ) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::SetRoute {
            id,
            selection,
            automatic_failover: false,
            retry_failed_input,
            persist_default,
            explicit_default,
        };
        self.next_request_id += 1;
        self.send_request(request).await?;
        Ok(id)
    }

    /// Apply an automatic target only if the daemon still approves its pool membership.
    /// Never persists a default: the user did not choose this route.
    pub async fn set_route_selection_for_failover(
        &mut self,
        selection: crate::provider::RouteSelection,
    ) -> Result<u64> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.send_request(Request::SetRoute {
            id,
            selection,
            automatic_failover: true,
            retry_failed_input: false,
            persist_default: false,
            explicit_default: false,
        })
        .await?;
        Ok(id)
    }

    /// Set or clear the session-scoped subagent model on the server.
    pub async fn set_subagent_model(&mut self, model: Option<String>) -> Result<()> {
        let request = Request::SetSubagentModel {
            id: self.next_request_id,
            model,
        };
        self.next_request_id += 1;
        self.send_request(request).await
    }

    /// Set a worker model on the server, for this session or (with `global`)
    /// as the server's own default.
    pub async fn set_agent_model(
        &mut self,
        target: String,
        model: Option<String>,
        global: bool,
    ) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::SetAgentModel {
            id,
            target,
            model,
            global,
        };
        self.next_request_id += 1;
        self.send_request(request).await?;
        Ok(id)
    }
}
