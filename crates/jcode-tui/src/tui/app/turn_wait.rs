//! The same input path stays active during connection attempts, provider
//! streaming, connectivity probes, online backoff and native bridge work.
use super::*;
use crate::network_retry::NetworkWaitNotice;
use tokio::sync::{broadcast, mpsc};

/// Keep the stream loop usable with synthetic input and no real terminal.
#[derive(Default)]
pub(super) struct InlineView<'a> {
    pub(super) terminal: Option<&'a mut DefaultTerminal>,
    pub(super) spinner: super::super::run_shell::StatusSpinnerRenderer,
    #[cfg(test)]
    pub(super) fail_after_receipt: bool,
}

impl InlineView<'_> {
    pub(super) fn draw(&mut self, app: &mut App) -> Result<()> {
        #[cfg(test)]
        if self.fail_after_receipt && app.cost.remote_call.pricing.is_some() {
            anyhow::bail!("terminal disconnected");
        }
        app.refresh_status_command();
        if let Some(terminal) = self.terminal.as_deref_mut() {
            self.spinner.draw_full(app, terminal)?;
        }
        Ok(())
    }

    pub(super) fn spin(&mut self, app: &App) -> Result<bool> {
        match self.terminal.as_deref_mut() {
            Some(terminal) => self.spinner.draw_status_spinner_only(app, terminal),
            None => Ok(false),
        }
    }
}

impl App {
    pub(super) fn handle_inline_event(&mut self, event: std::io::Result<Event>) -> bool {
        match event {
            Ok(Event::Key(key)) => {
                let key = jcode_tui_core::korean_input::normalize_key_event(key);
                self.update_copy_badge_key_event(key);
                self.observe_voice_key_release(&key);
                if !self.handle_voice_key_event(&key)
                    && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
                {
                    let scroll_only =
                        super::super::input::is_scroll_only_key(self, key.code, key.modifiers);
                    if let Err(error) = self.handle_key_press_event(key) {
                        crate::logging::warn(&format!("tui: inline key event: {error}"));
                    }
                    return !scroll_only;
                }
            }
            Ok(Event::Paste(text)) => {
                self.handle_paste(text);
                return true;
            }
            Ok(Event::FocusGained) => {
                crate::tui::reapply_configured_terminal_modes_after_focus();
                self.note_client_focus(true);
                self.set_client_focused(true);
            }
            Ok(Event::FocusLost) => {
                self.set_client_focused(false);
            }
            Ok(Event::Mouse(mouse)) if !matches!(mouse.kind, MouseEventKind::Moved) => {
                return !self.handle_mouse_event(mouse);
            }
            Ok(Event::Resize(_, _)) => return self.should_redraw_after_resize(),
            // A transient ConPTY focus error must not crash the turn.
            Err(error) => {
                crate::logging::warn(&format!("tui: transient inline input error: {error}"))
            }
            _ => {}
        }
        false
    }

    pub(super) fn cancel_inline_turn(&mut self) {
        self.cancel_requested = false;
        self.interleave_message = None;
        self.pending_soft_interrupts.clear();
        self.pending_soft_interrupt_requests.clear();
        self.clear_streaming_render_state();
        self.streaming.response_output.reset();
        self.stream_buffer.clear();
        self.streaming_tool_calls.clear();
        self.batch_progress = None;
        self.subagent_status = None;
        self.schedule_queued_dispatch_after_interrupt();
        self.push_display_message(DisplayMessage::system("Interrupted"));
    }

    /// Poll in place, never in a detached task. Cancellation drops even an
    /// indefinitely offline wait and cannot leave a retry running in the background.
    pub(super) async fn wait_inline<T>(
        &mut self,
        events: &mut (impl futures::Stream<Item = std::io::Result<Event>> + Unpin),
        mut bus: Option<&mut crate::bus::BusReceiver>,
        mut redraw: impl FnMut(&mut App) -> Result<()>,
        mut notices: Option<mpsc::UnboundedReceiver<NetworkWaitNotice>>,
        work: impl std::future::Future<Output = T>,
    ) -> Result<Option<T>> {
        tokio::pin!(work);
        let mut ticks = super::super::run_shell::redraw_timer(crate::tui::redraw_interval(self));
        loop {
            if self.cancel_requested {
                self.cancel_inline_turn();
                return Ok(None);
            }
            let draw = tokio::select! {
                biased;
                Some(event) = events.next() => self.handle_inline_event(event),
                result = &mut work => return Ok(Some(result)),
                Some(notice) = async { notices.as_mut()?.recv().await } => {
                    self.status = match notice {
                        NetworkWaitNotice::Offline { listener_summary } => {
                            ProcessingStatus::WaitingForNetwork { listener: listener_summary }
                        }
                        NetworkWaitNotice::OnlineRetry { attempt, max, .. } => {
                            ProcessingStatus::Connecting(crate::message::ConnectionPhase::Retrying { attempt, max })
                        }
                    };
                    true
                }
                _ = ticks.tick() => {
                    self.flush_pending_resize_redraw();
                    true
                }
                Some(event) = async { Some(bus.as_mut()?.recv().await) } => {
                    match event {
                        Err(broadcast::error::RecvError::Closed) => {
                            bus = None;
                            false
                        }
                        Ok(BusEvent::SubagentStatus(status)) if status.session_id == self.session.id => {
                            self.subagent_status = Some(match status.model {
                                Some(model) => format!("{} · {model}", status.status),
                                None => status.status,
                            });
                            true
                        }
                        Ok(BusEvent::BatchProgress(progress)) if progress.session_id == self.session.id => {
                            self.batch_progress = Some(progress);
                            true
                        }
                        other => super::super::local::handle_bus_event(self, other),
                    }
                }
            };
            if draw && !self.cancel_requested {
                redraw(self)?;
            }
        }
    }
}
