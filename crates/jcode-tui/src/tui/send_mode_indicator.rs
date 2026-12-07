use super::*;

pub(super) fn send_mode_indicator(app: &dyn TuiState) -> (&'static str, Color) {
    let mode = composer_mode(app.input(), app.is_remote_mode());
    if mode.is_shell() {
        ("$", shell_mode_color())
    } else if app.next_prompt_new_session_armed() {
        ("↗", rgb(120, 200, 255))
    } else if app.queue_mode() {
        ("⏳", queued_color())
    } else if let Some(ref conn) = app.connection_type() {
        let lower = conn.to_lowercase();
        if lower.contains("websocket") {
            ("󰌘", rgb(100, 200, 180))
        } else if lower.contains("subprocess") || lower.contains("cli") {
            ("󰆍", rgb(180, 160, 220))
        } else {
            ("󰖟", rgb(140, 180, 255))
        }
    } else {
        ("", asap_color())
    }
}

pub(super) fn draw_send_mode_indicator(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let indicator_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(1),
        width: area.width,
        height: 1,
    };

    let (icon, color) = send_mode_indicator(app);
    if !icon.is_empty() {
        let line = Line::from(Span::styled(icon, Style::default().fg(color)));
        let paragraph = Paragraph::new(line).alignment(Alignment::Right);
        frame.render_widget(paragraph, indicator_area);
    }
}

#[derive(Clone, Copy)]
enum QueuedMsgType {
    Pending,
    Interleave,
    Queued,
}
