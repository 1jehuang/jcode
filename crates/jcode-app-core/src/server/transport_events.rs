// Purpose: Unwrap turn-identity events for clients that do not support turn identity.
use super::*;

pub(super) fn event_for_transport(
    mut event: ServerEvent,
    supports_turn_identity: bool,
) -> Option<ServerEvent> {
    if supports_turn_identity {
        return Some(event);
    }
    loop {
        event = match event {
            ServerEvent::TurnEvent { event, .. } => *event,
            ServerEvent::TurnStarted { .. } | ServerEvent::TurnState { .. } => return None,
            event => return Some(event),
        };
    }
}
