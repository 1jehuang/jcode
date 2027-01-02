//! Coalesce and forward live bus updates for one subscribed connection.
use super::{
    Agent, Arc, BusEvent, ModelCatalogRetry, Mutex, ServerEvent, poll_agent_compaction_completion,
    todos_event_key, try_available_models_catalog_offloaded,
};
use crate::server::client_writer::{side_panel_for_client, todos_snapshot_event};
use tokio::sync::{broadcast::error::RecvError, mpsc::UnboundedSender};

#[derive(Default)]
pub(super) struct ClientBusUpdates {
    catalog_retry: ModelCatalogRetry,
    pub(super) last_available_models_snapshot: Option<Arc<str>>,
    // Session and payload of the last todo snapshot sent on this connection.
    pub(super) last_pushed_todos: Option<(String, String)>,
}

// Updates are best-effort. A closed receiver has no viewer, and must not
// interrupt processing or expose the contents of an undelivered event.
fn send_update(tx: &UnboundedSender<ServerEvent>, event: ServerEvent) {
    if tx.send(event).is_err() {
        crate::logging::debug("Client disconnected before bus update");
    }
}

impl ClientBusUpdates {
    pub(super) async fn wait_for_catalog(&self) {
        match self.catalog_retry.deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    }

    pub(super) async fn refresh_catalog(
        &mut self,
        agent: &Arc<Mutex<Agent>>,
        connection_id: &str,
        tx: &UnboundedSender<ServerEvent>,
    ) {
        let Some(catalog) = try_available_models_catalog_offloaded(agent).await else {
            self.catalog_retry.busy();
            return;
        };
        self.catalog_retry.complete();
        if self
            .last_available_models_snapshot
            .as_ref()
            .is_some_and(|previous| {
                Arc::ptr_eq(previous, &catalog.dedup_key)
                    || previous.as_ref() == catalog.dedup_key.as_ref()
            })
        {
            return;
        }
        if let Some(event) = catalog.live_event() {
            send_update(tx, event.clone());
        } else {
            crate::logging::warn(&format!(
                "Skipping oversized catalog for connection {} ({} bytes)",
                connection_id, catalog.encoded_len
            ));
        }
        self.last_available_models_snapshot = Some(Arc::clone(&catalog.dedup_key));
    }

    // Push the todo card to windows showing this session, so they do not each
    // poll for it. One todo-tool call writes todos, goals and plan in turn.
    // Do not resend identical snapshots.
    fn push_todos(&mut self, session_id: &str, tx: &UnboundedSender<ServerEvent>) {
        let event = todos_snapshot_event(session_id);
        let key = todos_event_key(&event);
        if key != self.last_pushed_todos {
            self.last_pushed_todos = key;
            send_update(tx, event);
        }
    }

    pub(super) fn forward(
        &mut self,
        bus_event: Result<BusEvent, RecvError>,
        client_session_id: &str,
        agent: &Arc<Mutex<Agent>>,
        tx: &UnboundedSender<ServerEvent>,
        model_usage_updates_enabled: bool,
        supports_pdf_panels: bool,
    ) {
        match bus_event {
            Ok(BusEvent::ModelUsageUpdated(route)) if model_usage_updates_enabled => {
                send_update(tx, ServerEvent::ModelUsageUpdated { route });
            }
            Ok(BusEvent::ModelsUpdated) => {
                // One pending refresh per connection. Repeated events must
                // not reset the busy backoff or allocate waiting tasks.
                self.catalog_retry.queue();
            }
            Ok(BusEvent::TodoStateStored(session_id)) if session_id == client_session_id => {
                self.push_todos(client_session_id, tx);
            }
            // Missed bus events may include a todo write or catalog update.
            // The client no longer polls, so refresh both rather than guess.
            Err(RecvError::Lagged(_)) => {
                self.catalog_retry.queue();
                self.push_todos(client_session_id, tx);
            }
            Ok(BusEvent::BatchProgress(progress)) if progress.session_id == client_session_id => {
                send_update(tx, ServerEvent::BatchProgress { progress });
            }
            Ok(BusEvent::SidePanelUpdated(update)) if update.session_id == client_session_id => {
                send_update(
                    tx,
                    ServerEvent::SidePanelState {
                        snapshot: side_panel_for_client(update.snapshot, supports_pdf_panels),
                    },
                );
            }
            Ok(BusEvent::AppletsUpdated(update)) if update.session_id == client_session_id => {
                send_update(
                    tx,
                    ServerEvent::AppletState {
                        session_id: update.session_id,
                        snapshot: update.snapshot,
                    },
                );
            }
            Ok(BusEvent::CompactionFinished) => {
                let agent = Arc::clone(agent);
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(event) = poll_agent_compaction_completion(agent).await {
                        send_update(&tx, event);
                    }
                });
            }
            _ => {}
        }
    }
}
