//! Onboarding-only dashboard (`jcode-onboarding-tui`, or `--onboarding`).
//!
//! Same chrome as the operator dashboard, but the body is a people list on the
//! left and the selected person's full onboarding timeline on the right.
//! `View.tabs[0]` holds the state filter, `View.cursor[0]` the selected person
//! and `View.cursor[1]` the selected timeline event, newest first.
use super::*;
use jcode_serverless::gateway::{OnboardingEvent, TenantOnboardingSnapshot};

pub(crate) const FILTERS: [&str; 4] = ["All", "Stuck", "No prompt", "Done"];

pub(crate) const HELP: &str = "Jcode Onboarding Dashboard (jcode-onboarding-tui)

  jcode-onboarding-tui [--gateway URL]   live onboarding view (default http://127.0.0.1:8788)
  jcode-onboarding-tui --demo            run with demo telemetry
  jcode-onboarding-tui --dump [WxH]      print one frame as plain text and exit

Also reachable as `jcode-serverless-tui --onboarding`.
Keys: j/k person/event · h/l filter · tab panel · enter view session · r refresh · q quit";

/// True when launched under an onboarding name or with `--onboarding`.
pub(crate) fn requested(args: &[String]) -> bool {
    args.iter().any(|a| a == "--onboarding")
        || std::env::args_os()
            .next()
            .and_then(|p| {
                std::path::Path::new(&p)
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with("jcode-onboarding"))
            })
            .unwrap_or(false)
}

fn state_rank(o: &TenantOnboardingSnapshot) -> u8 {
    match o.state.as_str() {
        "stuck" => 0,
        "not_started" => 1,
        _ => 2,
    }
}

fn last_activity(o: &TenantOnboardingSnapshot) -> u64 {
    o.events.iter().map(|e| e.at_unix_s).max().unwrap_or(0)
}

fn state_label(state: &str) -> (&'static str, ratatui::style::Color) {
    match state {
        "stuck" => ("STUCK", BAD),
        "not_started" => ("NO PROMPT", WARN),
        _ => ("DONE", GOOD),
    }
}

/// People in display order: stuck first, then no prompt, then done, newest first.
pub(crate) fn people(
    snap: &GatewayStatusSnapshot,
    filter: usize,
) -> Vec<&TenantOnboardingSnapshot> {
    let want = match filter {
        1 => Some("stuck"),
        2 => Some("not_started"),
        3 => Some("completed"),
        _ => None,
    };
    let mut people: Vec<_> = snap
        .onboarding
        .iter()
        .filter(|o| o.state != "completed" || !o.events.is_empty())
        .filter(|o| want.is_none_or(|w| o.state == w))
        .collect();
    people.sort_by_key(|o| (state_rank(o), std::cmp::Reverse(last_activity(o))));
    people
}

fn timeline_cursor(o: &TenantOnboardingSnapshot, view: &View) -> usize {
    view.cursor[1].min(o.events.len().saturating_sub(1))
}

fn event_session(event: &OnboardingEvent) -> Option<&str> {
    event
        .session_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
}

/// Prefer the latest foreground session on People. An explicit Timeline
/// selection still opens exactly that event, including background work.
pub(crate) fn selected_session(
    snap: &GatewayStatusSnapshot,
    view: &View,
) -> Option<(String, String)> {
    let list = people(snap, view.tabs[0]);
    let o = list.get(view.cursor[0].min(list.len().checked_sub(1)?))?;
    let mut events = o.events.iter().rev();
    let session = if view.focus == Panel::Runtime {
        events.nth(timeline_cursor(o, view)).and_then(event_session)
    } else {
        let background = transcript::background_sessions(snap);
        events
            .filter_map(event_session)
            .chain(o.onboarding_sessions.iter().rev().map(String::as_str))
            .min_by_key(|id| background.contains(&(o.tenant_id.as_str(), *id)))
    }?;
    Some((o.tenant_id.clone(), session.to_owned()))
}

/// Returns false to quit.
pub(crate) fn on_key(
    view: &mut View,
    code: KeyCode,
    mods: KeyModifiers,
    refresh: &mut bool,
) -> bool {
    let n = FILTERS.len();
    match code {
        KeyCode::Char('q') | KeyCode::Esc => return false,
        KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return false,
        KeyCode::Tab | KeyCode::BackTab => {
            view.focus = if view.focus == Panel::Workers {
                Panel::Runtime
            } else {
                Panel::Workers
            };
        }
        KeyCode::Left | KeyCode::Char('h') => {
            view.tabs[0] = (view.tabs[0] + n - 1) % n;
            view.cursor = [0, 0];
        }
        KeyCode::Right | KeyCode::Char('l') => {
            view.tabs[0] = (view.tabs[0] + 1) % n;
            view.cursor = [0, 0];
        }
        KeyCode::Up | KeyCode::Char('k') => step(view, -1),
        KeyCode::Down | KeyCode::Char('j') => step(view, 1),
        KeyCode::Char('r') => *refresh = true,
        _ => {}
    }
    true
}

fn step(view: &mut View, by: isize) {
    let i = view.focus as usize;
    view.cursor[i] = view.cursor[i].saturating_add_signed(by);
    if view.focus == Panel::Workers {
        view.cursor[1] = 0;
    }
}

pub(crate) fn draw(frame: &mut Frame, view: &View, state: &DashboardState) {
    let root = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(6),
        Constraint::Length(1),
    ])
    .split(frame.area());
    render_header(frame, root[0], state);
    let body =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).split(root[1]);
    render_people(frame, body[0], view, state);
    render_timeline(frame, body[1], view, state);
    let (row, next_panel) = if view.focus == Panel::Runtime {
        (" event · ", " people · ")
    } else {
        (" person · ", " timeline · ")
    };
    let line = fit_line(
        vec![
            bold("j/k", HEADER),
            s(row, MUTED),
            bold("h/l", HEADER),
            s(" filter · ", MUTED),
            bold("tab", HEADER),
            s(next_panel, MUTED),
            bold("enter", HEADER),
            s(" view session · ", MUTED),
            bold("r", HEADER),
            s(" refresh · ", MUTED),
            bold("q", HEADER),
            s(" quit", MUTED),
        ],
        root[2].width as usize,
    );
    frame.render_widget(Paragraph::new(line), root[2]);
}

pub(crate) fn dump(view: &View, state: &DashboardState, width: u16, height: u16) -> Result<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height))?;
    terminal.draw(|f| draw(f, view, state))?;
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    Ok(out)
}

fn card(title: Spans, focused: bool) -> Block<'static> {
    let mut spans = vec![s(" ", BORDER)];
    spans.extend(title);
    spans.push(s(" ", BORDER));
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if focused { ACCENT } else { BORDER }))
        .title(Line::from(spans))
}

fn render_header(frame: &mut Frame, area: Rect, state: &DashboardState) {
    let w = area.width.saturating_sub(2) as usize;
    let block = card(vec![bold("Jcode Onboarding", HEADER)], false);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut row1: Spans = if state.demo {
        pill("Demo", Tone::Warn)
    } else if state.snapshot.is_some() {
        pill(
            if state.poll_count % 2 == 0 {
                "Online"
            } else {
                "Online ·"
            },
            Tone::Ok,
        )
    } else {
        pill("Offline", Tone::Bad)
    };
    row1.push(s(format!("  {}", state.gateway_url), MUTED));
    if !state.demo && state.last_fetch_unix_s > 0 {
        let age = now_unix_s().saturating_sub(state.last_fetch_unix_s);
        row1.push(s(format!("  ·  live 1s ({age}s)"), FAINT));
    }
    let row2: Spans = if let Some(note) = &state.notice {
        vec![s(note.clone(), WARN)]
    } else if let Some(snap) = &state.snapshot {
        let count = |st: &str| snap.onboarding.iter().filter(|o| o.state == st).count();
        let done = count("completed");
        let total = snap.onboarding.len();
        let pct = if total == 0 {
            100
        } else {
            (done * 100 / total) as u8
        };
        let mut row = vec![
            bold(count("stuck").to_string(), BAD),
            s(" stuck  ·  ", MUTED),
            bold(count("not_started").to_string(), WARN),
            s(" logged in, no prompt  ·  ", MUTED),
            bold(done.to_string(), GOOD),
            s(" reached a reply  ·  activation ", MUTED),
        ];
        row.extend(limit_bar(pct, 10));
        row
    } else if let Some(err) = &state.last_error {
        vec![s(format!("error: {err}"), BAD)]
    } else {
        vec![s("waiting for gateway status…", MUTED)]
    };
    frame.render_widget(
        Paragraph::new(vec![fit_line(row1, w), fit_line(row2, w)]),
        inner,
    );
}

fn render_people(frame: &mut Frame, area: Rect, view: &View, state: &DashboardState) {
    let mut title: Spans = Vec::new();
    for (i, f) in FILTERS.iter().enumerate() {
        if i > 0 {
            title.push(s(" · ", FAINT));
        }
        title.push(if i == view.tabs[0] {
            bold(*f, ACCENT)
        } else {
            s(*f, MUTED)
        });
    }
    let block = card(title, view.focus == Panel::Workers);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let Some(snap) = &state.snapshot else { return };
    let list = people(snap, view.tabs[0]);
    if list.is_empty() {
        let msg = if snap.onboarding.is_empty() {
            "Gateway reports no onboarding data (older gateway?)."
        } else {
            "Nobody in this filter."
        };
        frame.render_widget(Paragraph::new(fit_line(vec![s(msg, MUTED)], w)), inner);
        return;
    }
    let now = now_unix_s();
    let sel = view.cursor[0].min(list.len() - 1);
    let rows = inner.height.saturating_sub(1) as usize;
    let first = sel.saturating_sub(rows.saturating_sub(1));
    let mut lines = vec![fit_line(
        vec![bold(
            format!("{:<10}{:<9}{:>8}  EMAIL", "STATE", "SESS/OK", "LAST"),
            HEADER,
        )],
        w,
    )];
    for (i, o) in list.iter().enumerate().skip(first).take(rows) {
        let (label, color) = state_label(&o.state);
        let last = match last_activity(o) {
            0 => "-".to_string(),
            t => fmt_uptime(now.saturating_sub(t)),
        };
        let mut line = fit_line(
            vec![
                s(format!("{label:<10}"), color),
                s(
                    format!(
                        "{:<9}",
                        format!("{}/{}", o.submitted_sessions, o.completed_sessions)
                    ),
                    INK,
                ),
                s(format!("{last:>8}  "), MUTED),
                bold(crate::tenant_email(snap, &o.tenant_id).to_owned(), INK),
            ],
            w,
        );
        if i == sel {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn event_color(kind: &str) -> ratatui::style::Color {
    match kind {
        "completed" => GOOD,
        "failed" | "no_reply" | "vault_import_failed" | "rejected" => BAD,
        "grant" => ACCENT,
        _ => INK,
    }
}

fn render_timeline(frame: &mut Frame, area: Rect, view: &View, state: &DashboardState) {
    let focused = view.focus == Panel::Runtime;
    let block = card(vec![bold("Timeline", HEADER)], focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let Some(snap) = &state.snapshot else { return };
    let list = people(snap, view.tabs[0]);
    let Some(o) = list.get(view.cursor[0].min(list.len().saturating_sub(1))) else {
        return;
    };
    let (label, color) = state_label(&o.state);
    let mut lines = vec![
        fit_line(
            vec![
                s(format!("{label} "), color),
                bold(crate::tenant_email(snap, &o.tenant_id).to_owned(), INK),
            ],
            w,
        ),
        fit_line(
            vec![s(
                format!(
                    "tenant {} · {} sessions, {} answered{}",
                    o.tenant_id,
                    o.submitted_sessions,
                    o.completed_sessions,
                    if o.reconstructed {
                        " · from checkpoints"
                    } else {
                        ""
                    }
                ),
                MUTED,
            )],
            w,
        ),
    ];
    let start = o
        .tracked_since_unix_s
        .or_else(|| o.events.first().map(|e| e.at_unix_s));
    if let (Some(first), Some(start)) = (o.first_completed_turn_unix_s, start) {
        lines.push(fit_line(
            vec![s(
                format!(
                    "first reply after {}",
                    fmt_uptime(first.saturating_sub(start))
                ),
                GOOD,
            )],
            w,
        ));
    }
    lines.push(Line::from(""));
    // Keep at least one event visible even when the summary fills a short pane.
    lines.truncate(inner.height.saturating_sub(1) as usize);
    let rows = inner.height as usize - lines.len();
    let cursor = timeline_cursor(o, view);
    let first = cursor.saturating_sub(rows.saturating_sub(1));
    let now = now_unix_s();
    let background = transcript::background_sessions(snap);
    for (i, e) in o.events.iter().rev().enumerate().skip(first).take(rows) {
        let (kind, detail) = onboarding::presentation(&o.tenant_id, e, &background);
        let selected = focused && i == cursor;
        let ago = if e.at_unix_s == 0 {
            "?".into()
        } else {
            fmt_uptime(now.saturating_sub(e.at_unix_s))
        };
        let session = match event_session(e) {
            Some(id) => format!("{} ", clip_str(id, 16)),
            None if selected => "no session · ".into(),
            None => String::new(),
        };
        let mut line = fit_line(
            vec![
                bold(if selected { "›" } else { " " }, ACCENT),
                s(format!("{ago:>7} ago "), MUTED),
                s(format!("{kind:<10} "), event_color(&e.kind)),
                s(session, FAINT),
                s(detail.to_owned(), INK),
            ],
            w,
        );
        if selected {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    if o.events.is_empty() {
        lines.push(fit_line(vec![s("No events recorded yet.", MUTED)], w));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_state() -> DashboardState {
        DashboardState {
            notice: None,
            gateway_url: "http://demo".into(),
            demo: true,
            snapshot: Some(demo_snapshot()),
            billing: Default::default(),
            aws_host: None,
            last_error: None,
            last_fetch_unix_s: 0,
            poll_count: 0,
        }
    }

    fn press(view: &mut View, code: KeyCode) {
        let mut refresh = false;
        assert!(on_key(view, code, KeyModifiers::NONE, &mut refresh));
    }

    #[test]
    fn onboarding_dump_shows_people_and_timeline() {
        let out = dump(&View::default(), &demo_state(), 140, 20).unwrap();
        assert!(out.contains("Jcode Onboarding"), "{out}");
        assert!(out.contains("STUCK"), "{out}");
        assert!(out.contains("409 Conflict"), "{out}");
    }

    #[test]
    fn enter_targets_latest_onboarding_session_and_filters_apply() {
        let state = demo_state();
        let snap = state.snapshot.as_ref().unwrap();
        let mut view = View::default();
        assert_eq!(
            selected_session(snap, &view),
            Some(("jeremy".into(), "sess_previous".into()))
        );
        for _ in 0..3 {
            press(&mut view, KeyCode::Char('l'));
        }
        assert_eq!(FILTERS[view.tabs[0]], "Done");
        assert_eq!(selected_session(snap, &view), None);
    }

    #[test]
    fn timeline_enter_opens_the_highlighted_earlier_session_without_clipping_its_id() {
        let mut state = demo_state();
        let earlier = "sess_1234567890界尾";
        let events = &mut state.snapshot.as_mut().unwrap().onboarding[0].events;
        events.insert(
            1,
            OnboardingEvent {
                at_unix_s: events[0].at_unix_s + 1,
                kind: "submitted".into(),
                session_id: Some(earlier.into()),
                detail: String::new(),
            },
        );
        let snap = state.snapshot.as_ref().unwrap();
        let mut view = View::default();
        press(&mut view, KeyCode::Tab);
        press(&mut view, KeyCode::Char('j'));
        // Only one event fits. The clipped label and full Enter target must agree.
        let out = dump(&view, &state, 82, 11).unwrap();
        assert!(
            out.lines()
                .any(|l| l.contains('›') && l.contains("sess_1234567890…")),
            "{out}"
        );
        assert_eq!(
            selected_session(snap, &view),
            Some(("jeremy".into(), earlier.into()))
        );

        press(&mut view, KeyCode::BackTab);
        assert_eq!(
            selected_session(snap, &view),
            Some(("jeremy".into(), "sess_previous".into()))
        );
        assert!(!dump(&view, &state, 120, 20).unwrap().contains('›'));
    }

    #[test]
    fn timeline_enter_never_falls_back_from_a_sessionless_event() {
        let state = demo_state();
        let snap = state.snapshot.as_ref().unwrap();
        let mut view = View::default();
        press(&mut view, KeyCode::Tab);
        press(&mut view, KeyCode::Down);
        assert_eq!(selected_session(snap, &view), None);
        let out = dump(&view, &state, 120, 20).unwrap();
        assert!(
            out.lines()
                .any(|l| l.contains('›') && l.contains("grant") && l.contains("no session")),
            "{out}"
        );
        press(&mut view, KeyCode::Up);
        assert_eq!(
            selected_session(snap, &view),
            Some(("jeremy".into(), "sess_previous".into()))
        );
    }

    #[test]
    fn people_prefers_chat_but_timeline_can_still_open_a_background_failure() {
        let mut state = demo_state();
        let worker = "sess_36d9194d-afa5-418a-be7d-37527c27aa59";
        let events = &mut state.snapshot.as_mut().unwrap().onboarding[0].events;
        for (kind, detail) in [
            (
                "submitted",
                "openai · **User:** <system-reminder> # Session Context Date: private",
            ),
            ("failed", "409 Conflict: cooling down"),
        ] {
            events.push(OnboardingEvent {
                session_id: Some(worker.into()),
                at_unix_s: now_unix_s(),
                kind: kind.into(),
                detail: detail.into(),
            });
        }
        let snap = state.snapshot.as_ref().unwrap();
        let mut view = View::default();
        assert_eq!(selected_session(snap, &view).unwrap().1, "sess_previous");
        press(&mut view, KeyCode::Tab);
        assert_eq!(selected_session(snap, &view).unwrap().1, worker);
        let timeline = dump(&view, &state, 200, 20).unwrap();
        let compact = onboarding_lines(snap, now_unix_s(), 200)
            .iter()
            .map(ToString::to_string)
            .collect::<String>();
        for text in [timeline, compact] {
            assert!(text.contains("Background") && text.contains("BG failed"));
            assert!(!text.contains("**User:**") && !text.contains("private"));
        }
    }

    #[test]
    fn people_can_open_a_display_before_the_first_submission() {
        let mut state = demo_state();
        let tenant = &mut state.snapshot.as_mut().unwrap().onboarding[0];
        tenant.onboarding_sessions.clear();
        tenant.events = vec![OnboardingEvent {
            session_id: Some("idle".into()),
            at_unix_s: now_unix_s(),
            kind: "client_view".into(),
            detail: "Client display connected".into(),
        }];
        let view = View::default();
        assert_eq!(
            selected_session(state.snapshot.as_ref().unwrap(), &view)
                .unwrap()
                .1,
            "idle"
        );
        let text = dump(&view, &state, 160, 20).unwrap();
        assert!(text.contains("Client display reported") && !text.contains("display connected"));
    }

    #[test]
    fn only_people_uses_the_onboarding_session_when_the_timeline_is_empty() {
        let mut snap = demo_snapshot();
        snap.onboarding[0].events.clear();
        let mut view = View::default();
        assert_eq!(
            selected_session(&snap, &view),
            Some(("jeremy".into(), "sess_previous".into()))
        );
        press(&mut view, KeyCode::Tab);
        assert_eq!(selected_session(&snap, &view), None);
    }
}
