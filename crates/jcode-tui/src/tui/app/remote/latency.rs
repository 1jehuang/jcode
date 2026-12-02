use super::{App, ServerEvent};
use crate::tui::backend::RemoteEventState;

pub(in crate::tui::app) fn handle_server_event(
    app: &mut App,
    event: ServerEvent,
    remote: &mut impl RemoteEventState,
) -> bool {
    let kind = crate::tui::cloud_latency::event_key(&event);
    let refresh_accounts = matches!(
        &event,
        ServerEvent::ModelChanged { .. }
            | ServerEvent::History { .. }
            | ServerEvent::AvailableModelsUpdated { .. }
            | ServerEvent::AccountUsage { .. }
            | ServerEvent::Done { .. }
    ) || matches!(
        &event, ServerEvent::TurnEvent { event, .. } if matches!(&**event, ServerEvent::Done { .. })
    ) || matches!(&event, ServerEvent::RuntimeCommandResult { command, data, .. } if command == "ssh_account" && matches!(data["operation"].as_str(), Some("default-account" | "unpin" | "rename")));
    let started = std::time::Instant::now();
    let redraw = super::server_events::handle_server_event(app, event, remote);
    if refresh_accounts {
        app.request_window_accounts(remote);
    }
    if let Some((kind, _)) = kind {
        crate::tui::cloud_latency::applied(kind, started, redraw);
    }
    redraw
}
