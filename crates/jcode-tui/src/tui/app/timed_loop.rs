use super::{App, DisplayMessage, commands::active_session_id};
use std::time::{Duration, Instant};

pub(super) struct TimedLoop {
    session: String,
    deadline: Instant,
    task: String,
    queued: Option<String>,
}

impl App {
    pub(super) fn handle_timed_loop(&mut self, text: &str) -> bool {
        let mut words = text.splitn(3, char::is_whitespace);
        if words.next() != Some("/loop") {
            return false;
        }
        let args = text[5..].trim();
        let usage = "Usage: /loop <hours> [task] | status | stop";
        let msg = match args {
            "" | "help" => usage.to_owned(),
            "stop" | "cancel" => {
                self.stop_timed_loop();
                "Loop off. Any current turn can finish.".to_owned()
            }
            "status" => self
                .timed_loop
                .as_ref()
                .filter(|s| s.session == active_session_id(self) && s.deadline > Instant::now())
                .map(|s| {
                    format!(
                        "Loop: {}s remaining",
                        s.deadline
                            .saturating_duration_since(Instant::now())
                            .as_secs()
                    )
                })
                .unwrap_or_else(|| "Loop off".into()),
            _ if self.is_replay
                || crate::tui::is_ssh_remote()
                || self.overnight_auto_poke.is_some()
                || self.cloud_handoff_blocks_work() =>
            {
                "Loop unavailable in this session.".into()
            }
            _ => {
                let mut parts = args.splitn(2, char::is_whitespace);
                let Ok(duration) =
                    crate::overnight::parse_duration(parts.next().unwrap_or_default())
                else {
                    self.push_display_message(DisplayMessage::error(usage));
                    return true;
                };
                let task = parts
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Continue the user's current task in this conversation.");
                self.stop_timed_loop();
                self.timed_loop = Some(TimedLoop {
                    session: active_session_id(self),
                    deadline: Instant::now()
                        + Duration::from_secs(u64::from(duration.minutes) * 60),
                    task: task.into(),
                    queued: None,
                });
                if !self.is_processing && !self.has_queued_followups() && !self.pending_turn {
                    self.queue_loop_turn();
                }
                format!(
                    "Loop on for {} min. /loop stop ends follow-ups.",
                    duration.minutes
                )
            }
        };
        self.push_display_message(DisplayMessage::system(msg));
        true
    }

    pub(super) fn stop_timed_loop(&mut self) {
        if let Some(prompt) = self.timed_loop.take().and_then(|s| s.queued) {
            self.queued_messages.retain(|m| m != &prompt);
            if !self.has_queued_followups() {
                self.pending_queued_dispatch = false;
            }
        }
    }

    pub(super) fn queue_loop_turn(&mut self) -> bool {
        let session = active_session_id(self);
        let Some(state) = self.timed_loop.as_mut() else {
            return false;
        };
        let left = state
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs();
        if left == 0 || state.session != session {
            self.stop_timed_loop();
            self.set_status_notice("Loop ended");
            return false;
        }
        let prompt = format!(
            "[Timed loop: {left}s remaining] {}\nMake substantive progress, verify results and improve them within the original scope. Do not repeat completed actions or bypass approvals.",
            state.task
        );
        state.queued = Some(prompt.clone());
        self.queued_messages.push(prompt);
        self.pending_queued_dispatch = true;
        true
    }
}
