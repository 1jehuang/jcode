use super::{RemoteConnection, RemoteRead};
use crate::protocol::{Request, ServerEvent};
use anyhow::Result;

impl RemoteConnection {
    /// Cycle the active model on the server
    pub async fn cycle_model(&mut self, direction: i8) -> Result<()> {
        let request = Request::CycleModel {
            id: self.next_request_id,
            direction,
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

    /// Set the active model on the server
    pub async fn set_model(&mut self, model: &str) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::SetModel {
            id,
            model: model.to_string(),
        };
        self.next_request_id += 1;
        self.send_request(request).await?;
        Ok(id)
    }

    /// A successful write does not imply the session accepted --model. The
    /// server may even defer that mutation while a resumed agent is busy.
    /// Fail closed before dispatching any startup work on a different route.
    pub(crate) async fn confirm_initial_model(&mut self, model: &str) -> Result<()> {
        let request = self.set_model(model).await?;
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
    ) -> Result<u64> {
        self.set_route_selection_with_retry(selection, false).await
    }

    pub(in crate::tui) async fn set_route_selection_with_retry(
        &mut self,
        selection: crate::provider::RouteSelection,
        retry_failed_input: bool,
    ) -> Result<u64> {
        self.set_route_selection_verified(selection, retry_failed_input, None)
            .await
    }

    pub(in crate::tui) async fn set_route_selection_verified(
        &mut self,
        selection: crate::provider::RouteSelection,
        retry_failed_input: bool,
        verification: Option<jcode_provider_core::AuthRouteVerification>,
    ) -> Result<u64> {
        let id = self.next_request_id;
        let request = Request::SetRoute {
            id,
            selection,
            automatic_failover: false,
            retry_failed_input,
            verification,
        };
        self.next_request_id += 1;
        self.send_request(request).await?;
        Ok(id)
    }

    /// Apply an automatic target only if the daemon still approves its pool membership.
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
            verification: None,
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
