use super::*;
use unicode_width::UnicodeWidthStr;

pub(crate) fn render(frame: &mut Frame, area: Rect, snap: &Snapshot, cursor: usize, focused: bool) {
    if area.is_empty() {
        return;
    }
    let w = area.width as usize;
    let height = area.height as usize;
    let now = now_unix_s();
    let indices = &snap.errors;
    let row = |i: usize| occurrence(&snap.session_usage, i);
    let (mut open, mut fixed, mut stopped, mut unknown) = (0, 0, 0, 0);
    let mut replied = 0;
    for (_, error) in indices.iter().copied().filter_map(row) {
        if now.saturating_sub(error.at_unix_s) >= 86400 {
            break;
        }
        match State::of(error) {
            State::Open => {
                open += 1;
                replied += usize::from(error.later_reply);
            }
            State::Resolved => fixed += 1,
            State::Cancelled => stopped += 1,
            State::Untracked => unknown += 1,
        }
    }
    let mut summary = vec![
        bold("24h ", HEADER),
        s(format!("{open} open"), HEADER),
        s(format!(" · {fixed} resolved"), GOOD),
        s(format!(" · {stopped} cancelled"), MUTED),
    ];
    if unknown > 0 {
        summary.push(s(format!(" · {unknown} untracked"), WARN));
    }
    if replied > 0 {
        summary.push(s(format!(" · {replied} open with a later reply"), MUTED));
    }
    summary.push(s("  |  Latest error per session · all ages below", MUTED));
    let mut lines = vec![fit_line(summary, w)];
    if indices.is_empty() {
        lines.push(fit_line(vec![s("No recorded errors.", MUTED)], w));
    } else {
        let selected = cursor.min(indices.len() - 1);
        let reserve = usize::from(height >= 3 && focused);
        let body = height - 1 - reserve;
        let start = (selected + 1).saturating_sub(body);
        let email_width = (w / 4).min(34);
        for (idx, &i) in indices.iter().enumerate().skip(start).take(body) {
            let Some((usage, e)) = row(i) else { continue };
            let (label, color) = badge(e);
            let status = if w >= 48 {
                format!("{label:<15} ")
            } else {
                format!("{:<9} ", State::of(e).label())
            };
            let age = session_columns::short_age(now, e.at_unix_s);
            let mut cells = vec![bold(status, color), s(format!("{age:>4} "), MUTED)];
            if w >= 60 {
                let email = clip_str(snap.email(&usage.tenant_id), email_width);
                cells.push(s(
                    format!("{email}{}", " ".repeat(email_width + 1 - email.width())),
                    INPUT_TINT,
                ));
            }
            if e.later_reply && w >= 60 {
                cells.push(s("later reply · ", MUTED));
            }
            cells.push(s(clip_str(&e.message, w), color));
            let mut line = fit_line(cells, w);
            if idx == selected && focused {
                line = line.style(Style::default().bg(SELECTION));
            }
            lines.push(line);
        }
        if reserve > 0
            && let Some((_, e)) = row(indices[selected])
        {
            lines.push(detail(e, now, w));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Keep the displayed occurrence pinned even as newer errors arrive. Enter
/// alone never performs a write. Only Ctrl+S saves a nonempty note or the
/// literal confirmation to reopen an already resolved error.
pub(crate) struct Editor {
    tenant_id: String,
    session_id: String,
    error: SessionErrorSnapshot,
    url: String,
    input: String,
}

impl Editor {
    pub(crate) fn start(state: &DashboardState, cursor: usize) -> Result<Self> {
        ensure!(!state.demo, "Demo is read-only");
        ensure!(state.last_error.is_none(), "Refresh stale status first");
        let snap = state.snapshot.as_ref().context("Waiting for status")?;
        let index = *snap.errors.get(cursor).context("No selected error")?;
        let (usage, e) =
            occurrence(&snap.session_usage, index).context("Selected error no longer available")?;
        ensure!(
            !e.occurrence_id.is_empty(),
            "Resolution tracking unavailable"
        );
        ensure!(
            State::of(e) != State::Cancelled,
            "Explicit stop, not an open error"
        );
        Ok(Self {
            tenant_id: usage.tenant_id.clone(),
            session_id: usage.session_id.clone(),
            error: e.clone(),
            url: endpoint(&state.gateway_url)?,
            input: String::new(),
        })
    }

    pub(crate) fn prompt(&self, width: usize) -> String {
        let label = if self.input.len() > 160 {
            "Over 160 bytes"
        } else if self.error.resolution.is_some() {
            "Type reopen"
        } else {
            "Verified fix"
        };
        let prefix = if width >= 52 {
            format!("{label} {}: ", short_id(&self.error))
        } else {
            format!("{label}: ")
        };
        let mut text = self.input.as_str();
        let space = width.saturating_sub(prefix.width() + 1);
        while text.width() > space
            && let Some(first) = text.chars().next()
        {
            text = &text[first.len_utf8()..];
        }
        clip_str(&format!("{prefix}{text}▏"), width)
    }

    pub(crate) fn render_hint(frame: &mut Frame) {
        let a = frame.area();
        if !a.is_empty() {
            let hint = clip_str(
                "Ctrl+S save · Esc cancel · 160 bytes max · editing pinned occurrence",
                a.width as usize,
            );
            frame.render_widget(
                ratatui::widgets::Clear,
                Rect::new(a.x, a.bottom() - 1, a.width, 1),
            );
            frame.render_widget(
                Paragraph::new(Line::from(bold(hint, WARN))),
                Rect::new(a.x, a.bottom() - 1, a.width, 1),
            );
        }
    }

    pub(crate) fn edit(&mut self, key: event::KeyEvent) -> bool {
        match key.code {
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return if self.error.resolution.is_some() {
                    self.input == "reopen"
                } else {
                    self.input.len() <= 160 && !self.input.trim().is_empty()
                };
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.input.len() <= 160 =>
            {
                self.input.push(ch)
            }
            _ => (),
        }
        false
    }

    pub(crate) fn save(self, token: &str) -> Result<String> {
        ensure!(!token.is_empty(), "Admin token required");
        let e = &self.error;
        let fix = e.resolution.is_none().then_some(self.input.as_str());
        save(&self.url, token, &self.tenant_id, &self.session_id, e, fix)
    }
}
