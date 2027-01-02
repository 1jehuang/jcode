//! A ring of painted rows for one terminal, never the full session list.
use super::*;
use ratatui::buffer::{Buffer, Cell};
use ratatui::widgets::Widget;
use std::sync::Weak;

#[derive(Default)]
pub(crate) struct Viewport {
    generation: Weak<Snapshot>,
    page: Option<SessionPage>,
    now: u64,
    keys: Vec<Option<RowKey>>,
    cells: Buffer,
}

impl Viewport {
    pub(crate) fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        snap: &Arc<Snapshot>,
        view: TableView,
        host: Option<&AwsHostStatus>,
    ) -> bool {
        if area.is_empty() {
            return false;
        }
        let width = usize::from(area.width);
        let height = usize::from(area.height - 1);
        let table = Table::new(snap, width, height, view);
        let TableView { page, now, .. } = view;
        let size = Rect::new(0, 0, area.width, area.height);
        let new_layout = self.cells.area != size || self.page != Some(page);
        if new_layout {
            self.cells = Buffer::empty(size);
            self.keys = vec![None; height];
            self.page = Some(page);
            self.cells.set_line(0, 0, &table.heading(), area.width);
        }
        // The weak handle prevents address reuse without keeping telemetry alive.
        let generation = Arc::downgrade(snap);
        if !Weak::ptr_eq(&self.generation, &generation) || self.now != now {
            self.generation = generation;
            self.now = now;
            self.keys.fill(None);
        }

        let mut y = area.y;
        let start = buf.index_of(area.x, y);
        buf.content[start..start + width].clone_from_slice(&self.cells.content[..width]);
        if height == 0 {
            return false;
        }
        y += 1;
        let mut animated = false;
        for key in table.rows(host) {
            // Adjacent viewports keep their overlapping rows in the same slots.
            // Row zero holds the heading. These lines are already clipped, so
            // paint their spans without a Paragraph's temporary grapheme list.
            let slot = key.index % height;
            let offset = (slot + 1) * width;
            if self.keys[slot] != Some(key) {
                if !new_layout {
                    self.cells.content[offset..offset + width].fill(Cell::EMPTY);
                }
                self.cells
                    .set_line(0, slot as u16 + 1, &table.row(key), area.width);
                self.keys[slot] = Some(key);
            }
            let start = buf.index_of(area.x, y);
            let target = &mut buf.content[start..start + width];
            target.clone_from_slice(&self.cells.content[offset..offset + width]);
            if key.animated {
                animated = true;
                // The status column leads with a one-cell spinner.
                target[0].set_symbol(order::spinner());
            }
            y += 1;
        }
        if let Some(detail) = table.detail {
            Paragraph::new(detail).render(Rect::new(area.x, y, area.width, 1), buf);
        }
        animated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionPage::*;

    /// Compare every cell (including styles, padding and wide continuations) to
    /// painting all visible lines as a single uncached Paragraph.
    #[track_caller]
    fn check(
        cache: &mut Viewport,
        snap: &Arc<Snapshot>,
        area: Rect,
        view: TableView,
        host: Option<&AwsHostStatus>,
    ) {
        let mut expected = Buffer::empty(Rect::new(0, 0, area.right() + 1, area.bottom() + 1));
        let mut actual = expected.clone();
        let (lines, animated) = render_session_rows(
            snap,
            area.width.into(),
            area.height.saturating_sub(1).into(),
            view,
            host,
        );
        Paragraph::new(lines).render(area, &mut expected);
        assert_eq!(cache.render(&mut actual, area, snap, view, host), animated);
        assert_eq!(actual, expected);
    }

    #[test]
    fn scrolling_focus_previews_and_resize_match_uncached_cells() {
        let mut raw = demo_snapshot();
        raw.working_sessions = Some(vec![]);
        raw.vault[0].email = Some("界e\u{301}@example.com".into());
        raw.session_usage[0].last_prompt = Some("🧑‍🚀 move 界\tand clip".into());
        raw.onboarding[0].feedback = Some(jcode_serverless::gateway::ExperienceFeedback {
            rating: Some(4),
            comment: "界\nfeedback".into(),
        });
        for i in 0..12 {
            let mut closed = raw.closed_sessions[0].clone();
            closed.session_id = format!("other-{i}");
            raw.closed_sessions.push(closed);
        }
        let snap = Snapshot::prepare(raw);
        let mut cache = Viewport::default();
        let now = now_unix_s();
        for (width, height, page) in [
            (230, 6, Activity),
            (230, 6, Accounts),
            (230, 6, Environments),
            (65, 6, Accounts),
            (65, 3, Activity),
            (65, 1, Activity),
            (1, 5, Activity),
            (0, 0, Activity),
            (120, 6, Activity),
        ] {
            let area = Rect::new(2, 3, width, height);
            for cursor in [0, 0, 1, 4, 5, 6, 7, 6, usize::MAX, 0] {
                check(&mut cache, &snap, area, page.view(cursor, true, now), None);
            }
            check(&mut cache, &snap, area, page.view(0, false, now), None);
        }
        assert_eq!(cache.keys.len(), 5);
    }

    #[test]
    fn clipped_rows_match_paragraph_across_column_breakpoints() {
        let mut raw = demo_snapshot();
        raw.working_sessions = Some(vec![]);
        raw.vault[0].email = Some("e\u{301}界🧑‍🚀@example.org".into());
        raw.session_usage[0].last_prompt = Some("界\t🧑‍🚀 move\n🇩🇪 ⬅️".repeat(4));
        raw.session_usage[0].execution_env = Some("🧑‍🚀界".into());
        let snap = Snapshot::prepare(raw);
        let mut cache = Viewport::default();
        let now = now_unix_s();
        for page in [Activity, Accounts, Environments] {
            for width in 1..=300 {
                let area = Rect::new(1, 1, width, 4);
                check(&mut cache, &snap, area, page.view(0, true, now), None);
            }
        }
    }

    #[test]
    fn cost_clock_and_generation_changes_do_not_reuse_stale_cells() {
        let mut raw = demo_snapshot();
        raw.working_sessions = Some(vec![]);
        let hw = raw.tenant_hardware.as_mut().unwrap();
        hw.instance_id = Some("i-test".into());
        hw.turn_cpu_host_shares.insert("jeremy".into(), 0.5);
        let mut host = AwsHostStatus {
            region: "us-east-1".into(),
            state: "running".into(),
            instance_id: hw.instance_id.clone(),
            instance_type: Some("t3.small".into()),
            public_ip: None,
            az: None,
            name: None,
            detail: String::new(),
        };
        let mut cache = Viewport::default();
        let area = Rect::new(0, 0, 160, 6);
        let snap = Snapshot::prepare(raw.clone());
        let now = now_unix_s();
        let accounts = Accounts.view(0, true, now);
        check(&mut cache, &snap, area, accounts, None);
        check(&mut cache, &snap, area, accounts, Some(&host));
        host.state = "stopped".into();
        check(&mut cache, &snap, area, accounts, Some(&host));
        check(&mut cache, &snap, area, Activity.view(0, true, now), None);
        let later = Activity.view(0, true, now + 60);
        check(&mut cache, &snap, area, later, None);
        drop(snap);
        assert!(cache.generation.upgrade().is_none());
        raw.vault[0].email = Some("replacement@example.com".into());
        raw.session_usage[0].last_error = None;
        let next = Snapshot::prepare(raw.clone());
        check(&mut cache, &next, area, later, None);
        raw.active_workers.clear();
        raw.connected_clients.clear();
        raw.recent_turns.clear();
        raw.closed_sessions.clear();
        let empty = Snapshot::prepare(raw);
        assert!(empty.rows.is_empty());
        check(&mut cache, &empty, area, later, None);
        check(
            &mut cache,
            &empty,
            Rect::new(0, 0, 160, 1),
            Activity.view(0, true, now),
            None,
        );
    }

    #[test]
    fn animated_hits_refresh_only_the_visible_spinner() {
        let snap = Snapshot::prepare(demo_snapshot());
        let mut cache = Viewport::default();
        for width in [1, 2, 120] {
            let area = Rect::new(0, 0, width, 2);
            let mut frame = Buffer::empty(area);
            assert_eq!(
                cache.render(&mut frame, area, &snap, Activity.view(0, true, 100), None),
                width > 1
            );
            if width > 1 {
                // Simulate a stale glyph without racing the actual spinner clock.
                cache.cells[(0, 1)].set_symbol("?");
            }
            frame.reset();
            assert_eq!(
                cache.render(&mut frame, area, &snap, Activity.view(0, true, 100), None),
                width > 1
            );
            if width == 1 {
                assert_eq!(frame[(0, 1)].symbol(), "…");
            } else {
                assert_eq!(cache.cells[(0, 1)].symbol(), "?");
                assert!(matches!(
                    frame[(0, 1)].symbol().chars().next(),
                    Some('\u{2800}'..='\u{28ff}')
                ));
                assert_eq!(frame[(0, 1)].bg, SELECTION);
            }
            assert!(!cache.render(
                &mut frame,
                area,
                &snap,
                Activity.view(usize::MAX, true, 100),
                None
            ));
        }
    }
}
