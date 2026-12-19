//! "History" tab: saved gateway transcripts and last-observed client displays.
//!
//! Data comes from the admin-only `GET /v1/admin/sessions` endpoint, polled in
//! the background every few seconds. The gateway caches parsed summaries, so
//! repeated polls stay cheap.

use super::*;
use jcode_serverless::gateway::session_index::SavedSessionSummary;

#[derive(Default)]
pub(super) struct Saved {
    pub sessions: Vec<SavedSessionSummary>,
    pub error: Option<String>,
    pub loaded: bool,
}

static SAVED: Mutex<Saved> = Mutex::new(Saved {
    sessions: Vec::new(),
    error: None,
    loaded: false,
});

fn saved() -> std::sync::MutexGuard<'static, Saved> {
    SAVED.lock().unwrap_or_else(|e| e.into_inner())
}

fn display_only(row: &SavedSessionSummary) -> bool {
    row.turns == 0 && row.bytes == 0 && row.preview.is_empty() && row.title == "Client display only"
}

fn background(row: &SavedSessionSummary) -> bool {
    row.turns == 1
        && matches!(row.preview.as_slice(), [turn] if transcript::is_auxiliary_preview(&row.session_id, &turn.prompt))
}

impl Saved {
    fn replace(&mut self, mut sessions: Vec<SavedSessionSummary>) {
        sessions.sort_by_cached_key(|s| {
            (
                background(s),
                std::cmp::Reverse(s.updated_at_unix_s),
                display_only(s),
            )
        });
        self.sessions = sessions;
        self.loaded = true;
        self.error = None;
    }
}

pub(super) fn selected_session(cursor: usize) -> Option<(String, String)> {
    let saved = saved();
    let row = saved
        .sessions
        .get(cursor)
        .or_else(|| saved.sessions.last())?;
    Some((row.tenant_id.clone(), row.session_id.clone()))
}

/// GET an admin endpoint and return the body.
fn admin_get(gateway_url: &str, token: Option<&str>, path: &str) -> Result<Vec<u8>> {
    let header = |tok: &str| format!("{}: {tok}", jcode_serverless::gateway::ADMIN_TOKEN_HEADER);
    if gateway_url.starts_with("https://") {
        let mut cmd = jcode_env::command("curl");
        cmd.args(["-skfS", "--max-time", "10"]);
        if let Some(tok) = token {
            cmd.args(["-H", &header(tok)]);
        }
        cmd.arg(format!("{}{path}", gateway_url.trim_end_matches('/')));
        let out = cmd.output()?;
        if !out.status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        return Ok(out.stdout);
    }
    let addr = gateway_url
        .strip_prefix("http://")
        .unwrap_or(gateway_url)
        .trim_end_matches('/');
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n");
    if let Some(tok) = token {
        req.push_str(&header(tok));
        req.push_str("\r\n");
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    if !head.starts_with("HTTP/1.1 200") {
        anyhow::bail!(
            "gateway returned {}",
            head.lines().next().unwrap_or("error")
        );
    }
    Ok(raw[split + 4..].to_vec())
}

/// Background poller. Older gateways without the endpoint show an explanation.
pub(super) fn start(gateway_url: String, token: Option<String>) {
    std::thread::spawn(move || {
        loop {
            let result = admin_get(&gateway_url, token.as_deref(), "/v1/admin/sessions")
                .and_then(|body| Ok(serde_json::from_slice::<Vec<SavedSessionSummary>>(&body)?));
            {
                let mut s = saved();
                match result {
                    Ok(list) => s.replace(list),
                    Err(e) => {
                        s.loaded = true;
                        s.error = Some(e.to_string());
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}

/// Word-wraps `text` into lines of at most `width` cells.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let need = unicode_width::UnicodeWidthStr::width(line.as_str())
                + usize::from(!line.is_empty())
                + unicode_width::UnicodeWidthStr::width(word);
            if need > width && !line.is_empty() {
                out.push(std::mem::take(&mut line));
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
    snap: &GatewayStatusSnapshot,
    cursor: usize,
    focused: bool,
) {
    let saved = saved();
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
                    format!("{:<20} ", clip_str(tenant_email(snap, &item.tenant_id), 20)),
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
                bold(tenant_email(snap, &item.tenant_id).to_string(), HEADER),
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
        saved().replace(vec![worker.clone(), display, chat]);
        let backend = TestBackend::new(120, 20);
        assert_eq!(
            selected_session(0),
            Some(("t1".into(), "session_fox_1".into()))
        );
        assert_eq!(selected_session(1).unwrap().1, "idle");
        assert_eq!(selected_session(usize::MAX).unwrap().1, worker.session_id);
        let mut terminal = Terminal::new(backend).unwrap();
        let snap = demo_snapshot();
        let mut frame = |cursor| -> String {
            terminal
                .draw(|f| render(f, f.area(), &snap, cursor, true))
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
