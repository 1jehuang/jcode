//! Drain a bounded burst before drawing, without polling delays between keys.
use super::*;

#[derive(Default)]
pub(crate) struct Input {
    pub keys: Vec<event::KeyEvent>,
    pub resized: bool,
}

impl Input {
    pub fn read(timeout: Duration) -> Result<Self> {
        let mut input = Self::default();
        // Bound even ignored events so sustained input cannot starve redraws.
        for i in 0..128 {
            if !event::poll(if i == 0 { timeout } else { Duration::ZERO })? {
                break;
            }
            input.push(event::read()?);
        }
        Ok(input)
    }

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
