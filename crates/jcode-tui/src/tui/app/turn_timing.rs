//! One user turn can span several requests, each of which can also contain
//! daemon-owned continuations. Only the former need elapsed time carried over.
use super::{App, Duration, Instant, Message, commands, commands_overnight};

#[derive(Clone, Copy, Default)]
struct Totals {
    elapsed: Duration,
    pokes: u32,
}

impl Totals {
    fn note_poke(&mut self) {
        self.pokes = self.pokes.saturating_add(1);
    }
}

#[derive(Default)]
pub(super) struct PokeTiming {
    pub(super) guard: crate::todo::AutoPokeGuard,
    // `elapsed` excludes the currently ticking segment.
    active: Totals,
    // A peer or queued poke can be identified only *after* Done. Freeze the
    // previous total rather than counting time spent idle between requests.
    completed: Option<Totals>,
}

impl App {
    pub(super) fn start_visible_turn(&mut self) {
        self.request_progress =
            (crate::config::config().display.request_progress_every > 0).then(Default::default);
        self.poke_timing = PokeTiming::default();
        self.visible_turn_started = Some(Instant::now());
    }

    pub(super) fn visible_turn_elapsed(&self) -> Option<Duration> {
        let start = self.visible_turn_started.or(self.processing_started)?;
        Some(
            self.poke_timing
                .active
                .elapsed
                .saturating_add(start.elapsed()),
        )
    }

    pub(super) fn finish_visible_turn(&mut self, elapsed: Option<Duration>, followup: bool) {
        let completed = elapsed.map(|elapsed| Totals {
            elapsed,
            ..self.poke_timing.active
        });
        if !followup {
            self.clear_visible_turn_started();
        }
        self.poke_timing.completed = completed;
    }

    /// The daemon keeps the same accepted request running, so the live clock
    /// already includes this work. Splitting it again would double count it.
    pub(super) fn note_daemon_poke(&mut self) {
        if self.is_processing && !self.is_replay && self.visible_turn_elapsed().is_some() {
            self.poke_timing.active.note_poke();
        }
    }

    /// Run after a successful dispatch. A batch containing user input is a
    /// new turn even if an automatic reminder was queued alongside it.
    pub(super) fn start_queued_turn_timing(&mut self, messages: &[String]) {
        if messages.is_empty() {
            return; // Hidden recovery reminders keep the original timer.
        }
        if messages.iter().all(|m| {
            commands::is_poke_message(m) || commands_overnight::is_overnight_auto_poke_message(m)
        }) {
            if !self.is_remote && commands::queued_messages_are_only_pokes(messages) {
                self.poke_timing.guard.begin(&self.session.messages);
            }
            self.start_poke_request();
        } else {
            self.start_visible_turn();
        }
    }

    pub(super) fn start_poke_request(&mut self) {
        if let Some(mut previous) = self.poke_timing.completed {
            previous.note_poke();
            self.poke_timing.active = previous;
            self.visible_turn_started = Some(self.processing_started.unwrap_or_else(Instant::now));
        }
    }

    pub(super) fn has_auto_pokes(&self) -> bool {
        self.poke_timing.active.pokes > 0
    }

    pub(super) fn turn_duration_label(&self, secs: f32) -> String {
        let ms = (secs.max(0.0) * 1000.0).round() as u64;
        let total = Message::format_duration(ms);
        match self.poke_timing.active.pokes {
            0 => total,
            1 => format!("{total} total (1 poke)"),
            pokes => format!("{total} total ({pokes} pokes)"),
        }
    }
}
