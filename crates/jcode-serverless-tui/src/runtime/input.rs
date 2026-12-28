//! Drain a bounded burst before drawing, without polling delays between keys.
use super::*;
use futures_core::Stream;
use std::pin::Pin;
use std::task::{Context, Poll, Wake, Waker};

/// Notifications are hints, not data. A single queued wake covers every
/// published result and every buffered key until the next pass of the UI.
struct Notify(mpsc::SyncSender<()>);

impl Wake for Notify {
    fn wake(self: Arc<Self>) {
        // Full means the UI is already notified. Disconnected means it quit.
        match self.0.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(()) | mpsc::TrySendError::Disconnected(())) => {}
        }
    }
}

pub(crate) struct Events {
    stream: Option<event::EventStream>,
    pub waker: Waker,
    ready: mpsc::Receiver<()>,
}

impl Events {
    pub fn new() -> Self {
        let (tx, ready) = mpsc::sync_channel(1);
        Self {
            stream: None,
            waker: Waker::from(Arc::new(Notify(tx))),
            ready,
        }
    }

    /// Stop the terminal reader before another program takes over stdin.
    /// The next wait recreates it after the dashboard resumes in raw mode.
    pub fn suspend(&mut self) {
        self.stream = None;
    }

    pub fn read(&mut self, timeout: Duration) -> Result<Input> {
        let mut stream = Pin::new(self.stream.get_or_insert_with(event::EventStream::new));
        let mut cx = Context::from_waker(&self.waker);
        let mut input = Input::default();
        // Arm the reader before sleeping. Recheck queued keys on any wake so
        // Enter acts on the displayed generation even when a poll also lands.
        for i in 0..128 {
            let mut next = stream.as_mut().poll_next(&mut cx);
            if i == 0 && next.is_pending() {
                match self.ready.recv_timeout(timeout) {
                    Ok(()) => next = stream.as_mut().poll_next(&mut cx),
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        anyhow::bail!("event loop stopped")
                    }
                }
            }
            match next {
                Poll::Ready(Some(event)) => input.push(event?),
                Poll::Ready(None) => anyhow::bail!("terminal reader stopped"),
                Poll::Pending => break,
            }
        }
        Ok(input)
    }
}

#[derive(Default)]
pub(crate) struct Input {
    pub keys: Vec<event::KeyEvent>,
    pub resized: bool,
}

impl Input {
    fn push(&mut self, event: Event) {
        match event {
            Event::Key(k) if matches!(k.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
                self.keys.push(k);
            }
            Event::Resize(..) => self.resized = true,
            _ => {}
        }
    }
}

impl View {
    pub(super) fn history_visible(&self) -> bool {
        self.tabs[0] == 6 && (!self.zoom || self.focus == Panel::Workers)
    }

    /// Clamp after *each* move, not just at draw time: holding Down at the
    /// last row must not leave a backlog of invisible steps for Up to undo.
    pub(super) fn clamp_cursors(&mut self, state: &DashboardState, onboarding: bool) {
        let Some(snap) = state.snapshot.as_ref() else {
            // Keep the restored view until the first poll after a hot reload.
            return;
        };
        let clamp = |cursor: &mut usize, len: usize| *cursor = (*cursor).min(len.saturating_sub(1));
        if onboarding {
            let people = &snap.people[self.tabs[0]];
            clamp(&mut self.cursor[0], people.len());
            let events = people
                .get(self.cursor[0])
                .map_or(0, |&i| snap.onboarding[i].events.len());
            clamp(&mut self.cursor[1], events);
            return;
        }
        let rows = match self.tabs[0] {
            0 | 4 | 5 => snap.rows.len(),
            1 => snap.connected_clients.len(),
            2 => snap.active_workers.len(),
            6 if !state.history.loaded => return,
            6 => state.history.sessions.len(),
            errors::TAB => snap.errors.len(),
            _ => 0,
        };
        clamp(&mut self.cursor[0], rows);
        clamp(
            &mut self.cursor[1],
            if self.tabs[1] == 1 {
                snap.vault.len()
            } else {
                0
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeups_coalesce_and_the_job_result_is_ready_before_its_wake() {
        let events = Events::new();
        for _ in 0..100 {
            events.waker.wake_by_ref();
        }
        assert_eq!(events.ready.try_recv(), Ok(()));
        assert_eq!(events.ready.try_recv(), Err(mpsc::TryRecvError::Empty));

        let mut job = Some(Job::spawn(&events.waker, || 42));
        events.ready.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(Job::take(&mut job, || 0), Some(42));
        assert!(job.is_none());
    }

    #[test]
    fn resize_and_repeat_are_kept_in_a_batch_but_release_is_not_a_move() {
        let mut input = Input::default();
        for kind in [
            KeyEventKind::Press,
            KeyEventKind::Repeat,
            KeyEventKind::Release,
        ] {
            let mut key = event::KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
            key.kind = kind;
            input.push(Event::Key(key));
            input.push(Event::Resize(80, 30));
        }
        assert!(input.resized);
        assert_eq!(input.keys.len(), 2);
    }

    #[test]
    fn holding_down_at_end_never_swallows_an_up_event() {
        let s = DashboardState {
            snapshot: Some(Snapshot::prepare(demo_snapshot())),
            ..Default::default()
        };
        for tab in [0, 1, 2, 4, 5] {
            let mut view = View {
                tabs: [tab, 0],
                ..View::default()
            };
            for _ in 0..100 {
                view.on_key(KeyCode::Down, KeyModifiers::NONE, &mut false);
                view.clamp_cursors(&s, false);
            }
            let end = view.cursor[0];
            assert!((1..5).contains(&end));
            view.on_key(KeyCode::Up, KeyModifiers::NONE, &mut false);
            view.clamp_cursors(&s, false);
            assert_eq!(view.cursor[0], end - 1);
        }
    }
}
