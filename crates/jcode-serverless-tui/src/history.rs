//! "History" tab: saved gateway transcripts and last-observed client displays.
//!
//! Data comes from the admin-only `GET /v1/admin/sessions` endpoint, polled in
//! the background only while this tab is visible. The displayed list stays
//! immutable until the next sorted result is ready.

use super::*;
use jcode_serverless::gateway::session_index::SavedSessionSummary;
use runtime::Job;
use std::task::Waker;

#[derive(Default)]
pub(super) struct Saved {
    pub sessions: Vec<SavedSessionSummary>,
    pub error: Option<String>,
    pub loaded: bool,
}

fn display_only(row: &SavedSessionSummary) -> bool {
    row.turns == 0 && row.bytes == 0 && row.preview.is_empty() && row.title == "Client display only"
}

fn background(row: &SavedSessionSummary) -> bool {
    row.turns == 1
        && matches!(row.preview.as_slice(), [turn] if transcript::is_auxiliary_preview(&row.session_id, &turn.prompt))
}

impl Saved {
    fn new(mut sessions: Vec<SavedSessionSummary>) -> Self {
        sessions.sort_by_cached_key(|s| {
            (
                background(s),
                std::cmp::Reverse(s.updated_at_unix_s),
                display_only(s),
            )
        });
        Self {
            sessions,
            loaded: true,
            error: None,
        }
    }
}

pub(super) fn selected_session(saved: &Saved, cursor: usize) -> Option<(String, String)> {
    let row = saved
        .sessions
        .get(cursor)
        .or_else(|| saved.sessions.last())?;
    Some((row.tenant_id.clone(), row.session_id.clone()))
}

/// The UI owns the schedule. There is at most one read in flight, including
/// when the operator repeatedly switches tabs or requests a manual refresh.
pub(super) struct Poller {
    pending: Option<Job<Result<Saved>>>,
    next: Option<Instant>,
    waker: Waker,
}

impl Poller {
    pub fn new(waker: Waker) -> Self {
        Self {
            pending: None,
            next: None,
            waker,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    pub fn update(
        &mut self,
        displayed: &mut DashboardState,
        visible: bool,
        refresh: bool,
        token: Option<&str>,
    ) -> bool {
        let Some(result) = self.poll(visible, refresh, &displayed.gateway_url, token) else {
            return false;
        };
        let saved = match result {
            Ok(saved) => saved,
            Err(e) if displayed.history.sessions.is_empty() => Saved {
                error: Some(e.to_string()),
                loaded: true,
                ..Default::default()
            },
            // A transient failure must not discard a usable list or change Enter's target.
            Err(_) => return false,
        };
        displayed.history = Arc::new(saved);
        visible
    }

    fn poll(
        &mut self,
        visible: bool,
        refresh: bool,
        url: &str,
        token: Option<&str>,
    ) -> Option<Result<Saved>> {
        if let Some(result) = Job::take(&mut self.pending, || {
            Err(anyhow::anyhow!("History reader stopped"))
        }) {
            self.next = Some(Instant::now() + Duration::from_secs(5));
            return Some(result);
        }
        if visible
            && self.pending.is_none()
            && (refresh || self.next.is_none_or(|t| Instant::now() >= t))
        {
            let url = url.to_owned();
            let token = token.map(str::to_owned);
            self.next = None;
            self.pending = Some(Job::spawn(&self.waker, move || {
                let body = admin_get(&url, token.as_deref(), "/v1/admin/sessions", 10)
                    .map_err(|_| anyhow::anyhow!("could not load saved sessions from gateway"))?;
                Ok(Saved::new(serde_json::from_slice(&body)?))
            }));
        }
        None
    }
}

/// Word-wraps `text` into lines of at most `width` cells.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        let mut used = 0;
        for word in para.split_whitespace() {
            let word_width = unicode_width::UnicodeWidthStr::width(word);
            let need = used + usize::from(!line.is_empty()) + word_width;
            if need > width && !line.is_empty() {
                out.push(std::mem::take(&mut line));
                used = word_width;
            } else {
                used = need;
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        out.push(clip_str(&line, width));
    }
    out
}

pub(super) fn render(
    frame: &mut Frame,
    area: Rect,
    snap: &Snapshot,
    saved: &Saved,
    cursor: usize,
    focused: bool,
) {
    let now = now_unix_s();
    if saved.sessions.is_empty() {
        let msg = match (&saved.error, saved.loaded) {
            (Some(e), _) => format!("Saved sessions unavailable: {e}"),
            (None, false) => "Loading saved sessions…".into(),
            (None, true) => "No saved sessions.".into(),
        };
        frame.render_widget(
            Paragraph::new(fit_line(vec![s(msg, MUTED)], area.width as usize)),
            area,
        );
        return;
    }
    let wide = area.width >= 90;
    let [list_area, preview_area] = if wide {
        let c = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);
        [c[0], c[1]]
    } else {
        [area, Rect::default()]
    };
    let w = list_area.width as usize;
    let height = list_area.height.saturating_sub(1) as usize;
    let selected = cursor.min(saved.sessions.len() - 1);
    let first = (selected + 1).saturating_sub(height);
    let mut lines = vec![fit_line(
        vec![bold(
            format!(
                "{:<8} {:<20} {:>5}  TITLE  ({} sessions)",
                "UPDATED",
                "TENANT EMAIL",
                "TURNS",
                saved.sessions.len()
            ),
            HEADER,
        )],
        w,
    )];
    for (idx, item) in saved.sessions.iter().enumerate().skip(first).take(height) {
        let mut line = fit_line(
            vec![
                s(
                    format!(
                        "{:<8} ",
                        clip_str(&fmt_uptime(now.saturating_sub(item.updated_at_unix_s)), 8)
                    ),
                    MUTED,
                ),
                s(
                    format!("{:<20} ", clip_str(snap.email(&item.tenant_id), 20)),
                    HEADER,
                ),
                s(
                    format!("{:>5}  ", item.turns),
                    if display_only(item) {
                        MUTED
                    } else if item.turns == 0 {
                        BAD
                    } else {
                        GOOD
                    },
                ),
                if background(item) {
                    s("Background · memory extraction", MUTED)
                } else {
                    s(item.title.replace(['\n', '\r'], " "), INK)
                },
            ],
            w,
        );
        if focused && idx == selected {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), list_area);

    if !wide {
        return;
    }
    let item = &saved.sessions[selected];
    let pw = preview_area.width.saturating_sub(2) as usize;
    let age = fmt_uptime(now.saturating_sub(item.updated_at_unix_s));
    let summary = if display_only(item) {
        format!("Client display observed {age} ago")
    } else if background(item) {
        format!("Background · memory extraction · {age} ago")
    } else {
        format!(
            "{} turns · {} KB · updated {age} ago",
            item.turns,
            item.bytes / 1024
        )
    };
    let mut out = vec![
        fit_line(
            vec![
                bold(snap.email(&item.tenant_id).to_string(), HEADER),
                s(format!("  {}", item.session_id), ACCENT),
            ],
            pw,
        ),
        fit_line(vec![s(summary, MUTED)], pw),
    ];
    if item.turns > item.preview.len() {
        out.push(fit_line(
            vec![s(
                format!("… {} earlier turns", item.turns - item.preview.len()),
                FAINT,
            )],
            pw,
        ));
    }
    let preview = if background(item) {
        out.push(fit_line(
            vec![s("Enter to inspect reconstructed chat", MUTED)],
            pw,
        ));
        &[][..]
    } else {
        item.preview.as_slice()
    };
    for turn in preview {
        out.push(Line::default());
        for (i, l) in wrap(&turn.prompt, pw.saturating_sub(2))
            .into_iter()
            .enumerate()
        {
            out.push(Line::from(vec![
                bold(if i == 0 { "› " } else { "  " }, INPUT_TINT),
                s(l, INPUT_TINT),
            ]));
        }
        if turn.response.is_empty() {
            out.push(Line::from(s("  (no reply)", BAD)));
        }
        for l in wrap(&turn.response, pw.saturating_sub(2)) {
            out.push(Line::from(vec![s("  ", INK), s(l, INK)]));
        }
    }
    // Keep the header and the newest turn visible, like a chat view.
    let h = preview_area.height as usize;
    let shown: Vec<Line> = if out.len() <= h {
        out
    } else {
        let tail = out.len() - h.saturating_sub(2);
        out[..2].iter().chain(&out[tail..]).cloned().collect()
    };
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(BORDER));
    frame.render_widget(Paragraph::new(shown).block(block), preview_area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::gateway::session_index::SavedSessionTurn;

    #[test]
    fn hidden_or_fresh_history_does_not_start_a_read() {
        let mut poller = Poller::new(Waker::noop().clone());
        let mut displayed = DashboardState::default();
        for refresh in [false, true] {
            assert!(!poller.update(&mut displayed, false, refresh, None));
            assert!(poller.pending.is_none());
        }
        poller.next = Some(Instant::now() + Duration::from_secs(60));
        assert!(!poller.update(&mut displayed, true, false, None));
        assert!(poller.pending.is_none());
    }

    #[test]
    fn history_tab_lists_sessions_and_previews_newest_turns() {
        let chat = SavedSessionSummary {
            tenant_id: "t1".into(),
            session_id: "session_fox_1".into(),
            title: "fix the login bug".into(),
            turns: 9,
            bytes: 4096,
            updated_at_unix_s: now_unix_s() - 120,
            preview: vec![
                SavedSessionTurn {
                    prompt: "what broke".into(),
                    response: "The token refresh path drops the cookie.".into(),
                },
                SavedSessionTurn {
                    prompt: "hello?".into(),
                    response: String::new(),
                },
            ],
        };
        let worker = SavedSessionSummary {
            tenant_id: "t1".into(),
            session_id: "sess_36d9194d-afa5-418a-be7d-37527c27aa59".into(),
            title: "**User:**".into(),
            turns: 1,
            bytes: 128,
            updated_at_unix_s: chat.updated_at_unix_s + 1,
            preview: vec![SavedSessionTurn {
                prompt: "**User:**\n<system-reminder>\n# Session Context\nDate: private".into(),
                response: "internal extraction output".into(),
            }],
        };
        let display = SavedSessionSummary {
            tenant_id: "t1".into(),
            session_id: "idle".into(),
            title: "Client display only".into(),
            updated_at_unix_s: chat.updated_at_unix_s - 1,
            ..Default::default()
        };
        let saved = Saved::new(vec![worker.clone(), display, chat]);
        let backend = TestBackend::new(120, 20);
        assert_eq!(
            selected_session(&saved, 0),
            Some(("t1".into(), "session_fox_1".into()))
        );
        assert_eq!(selected_session(&saved, 1).unwrap().1, "idle");
        assert_eq!(
            selected_session(&saved, usize::MAX).unwrap().1,
            worker.session_id
        );
        let mut terminal = Terminal::new(backend).unwrap();
        let snap = Snapshot::prepare(demo_snapshot());
        let mut frame = |cursor| -> String {
            terminal
                .draw(|f| render(f, f.area(), &snap, &saved, cursor, true))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect()
        };
        let text = frame(0);
        for want in [
            "fix the login bug",
            "Client display only",
            "Background",
            "session_fox_1",
            "9 turns",
            "7 earlier turns",
            "› what broke",
            "drops the cookie",
            "(no reply)",
        ] {
            assert!(text.contains(want), "missing {want:?}");
        }
        let idle = frame(1);
        assert!(idle.contains("Client display observed") && !idle.contains("0 KB"));
        let bg = frame(2);
        assert!(bg.contains("reconstructed chat"));
        assert!(
            !bg.contains("**User:**")
                && !bg.contains("private")
                && !bg.contains("internal extraction output")
        );
    }
}
