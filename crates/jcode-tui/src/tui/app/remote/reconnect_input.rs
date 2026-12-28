use super::super::{App, handle_terminal_event_while_disconnected};
use crate::bus::BusEvent;
use anyhow::Result;
use crossterm::event::Event;
use futures::{Stream, StreamExt};
use ratatui::{Terminal, backend::Backend};
use tokio::sync::broadcast;

/// Service one UI wake while waiting for a socket, reload or retry timer.
/// A clipboard shortcut starts a background read, unlike a bracketed paste
/// which already contains its text. Both must update the draft immediately.
pub(super) async fn disconnected_input<B: Backend>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    events: &mut (impl Stream<Item = std::io::Result<Event>> + Unpin),
    bus: &mut crate::bus::BusReceiver,
    redraw: &mut tokio::time::Interval,
) -> Result<bool>
where
    B::Error: Send + Sync + 'static,
{
    let draw = tokio::select! {
        event = events.next() => return handle_terminal_event_while_disconnected(app, terminal, event),
        _ = redraw.tick() => true,
        event = bus.recv() => match event {
            Ok(BusEvent::ClipboardPasteCompleted(result)) => app.handle_clipboard_paste_completed(result),
            // Only clipboard completions are part of disconnected input.
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => false,
            Err(broadcast::error::RecvError::Closed) => anyhow::bail!("TUI event bus closed"),
        },
    };
    if draw {
        app.draw_connecting(terminal)?;
    }
    Ok(app.should_quit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{ClipboardPasteCompleted, ClipboardPasteContent, ClipboardPasteKind};
    use ratatui::backend::TestBackend;
    use tokio::time::{Duration, Instant};

    #[tokio::test]
    async fn clipboard_completion_draws_without_another_key_or_connection() {
        let mut app = App::new_for_remote(None);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut events = futures::stream::pending();
        let source = crate::bus::Bus::new_isolated_for_tests();
        let mut rx = source.subscribe();
        let delay = Duration::from_secs(60);
        let mut redraw = tokio::time::interval_at(Instant::now() + delay, delay);
        source.publish(BusEvent::ClipboardPasteCompleted(ClipboardPasteCompleted {
            session_id: app.remote_client_instance_id.clone(),
            kind: ClipboardPasteKind::Smart,
            content: ClipboardPasteContent::Text("early paste".into()),
        }));

        let wake = disconnected_input(&mut app, &mut terminal, &mut events, &mut rx, &mut redraw);
        let quit = tokio::time::timeout(Duration::from_secs(2), wake)
            .await
            .unwrap()
            .unwrap();
        assert!(!quit);
        assert_eq!(app.input, "early paste");
        let frame: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(frame.contains("early paste"));
    }
}
