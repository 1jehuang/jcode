use super::*;

/// The composer's right-edge control pill.
///
/// Under Centre Rail this is a hairline box (`[ text ]`) pinned to the right of
/// the last composer row, the way the reference draws `enter`. The label names
/// what Enter will do right now: `enter` (send), `queue` (defer while a turn
/// runs), or `$` (shell).
const PILL_OPEN: &str = "[";
const PILL_CLOSE: &str = "]";

/// What the composer's Enter pill says, or `None` when no pill fits.
///
/// The label is decided from live state, not a static table: a running turn
/// re-arms Enter to queue, so the pill names that instead of promising a send
/// the operator cannot have yet.
pub(super) fn send_mode_label(app: &dyn TuiState) -> Option<String> {
    let mode = composer_mode(app.input(), app.is_remote_mode());
    if mode.is_shell() {
        return Some("$".to_string());
    }
    if app.next_prompt_new_session_armed() {
        return Some("↗".to_string());
    }
    if app.queue_mode() {
        return Some("queue".to_string());
    }
    if app.is_processing() && !app.input().is_empty() {
        return Some("queue".to_string());
    }
    Some("enter".to_string())
}

/// Cells the pill occupies on the composer row, including the one-cell gap
/// that keeps it off the typed text.
///
/// Density comes first: the pill is dropped entirely on narrow rows rather
/// than stealing typing space (AGENTS.md: chrome must not cost the operator
/// width). `min_text_cells` is the width the row needs for typed text; the
/// pill is bought only out of whatever is left after that.
pub(super) fn send_mode_reserved_width_for_composer(
    app: &dyn TuiState,
    area_width: usize,
    prompt_len: usize,
    min_text_cells: usize,
) -> usize {
    if area_width <= prompt_len {
        return 0;
    }
    let available_after_text = area_width.saturating_sub(prompt_len + min_text_cells);
    match send_mode_label(app) {
        Some(label) => {
            let pill = send_mode_reserved_width_for(&label);
            if pill <= available_after_text { pill } else { 0 }
        }
        None => 0,
    }
}

/// Cells the pill occupies on the composer row, including the one-cell gap
/// that keeps it off the typed text.
pub(super) fn send_mode_reserved_width_for(label: &str) -> usize {
    let label_cells = unicode_width::UnicodeWidthStr::width(label);
    unicode_width::UnicodeWidthStr::width(PILL_OPEN)
        + label_cells
        + unicode_width::UnicodeWidthStr::width(PILL_CLOSE)
        + 1
}

/// Cells the composer's Enter pill occupies, so wrapped-line geometry and
/// the drawn pill never disagree.
pub(super) fn send_mode_reserved_width(app: &dyn TuiState) -> usize {
    match send_mode_label(app) {
        Some(label) => send_mode_reserved_width_for(&label),
        None => 0,
    }
}

/// The colour of the pill's border and label.
///
/// A pending action (queueing, new session) is live green so the operator sees
/// that Enter has been re-armed; the ordinary send pill is rule-coloured, the
/// quietest structural ink in the sheet.
fn send_mode_pill_color(app: &dyn TuiState) -> Color {
    let mode = composer_mode(app.input(), app.is_remote_mode());
    if mode.is_shell() {
        return shell_mode_color();
    }
    if app.next_prompt_new_session_armed() {
        return ai_color();
    }
    if app.queue_mode() || (app.is_processing() && !app.input().is_empty()) {
        return queued_color();
    }
    dim_color()
}

pub(super) fn draw_send_mode_indicator(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let Some(label) = send_mode_label(app) else {
        return;
    };

    let pill = send_mode_reserved_width_for(&label);
    if pill == 0 || (area.width as usize) < pill {
        return;
    }
    let indicator_area = Rect {
        x: area.x + area.width - pill as u16,
        y: area.y + area.height.saturating_sub(1),
        width: pill as u16,
        height: 1,
    };
    let (open, close) = (PILL_OPEN, PILL_CLOSE);
    let style = Style::default().fg(send_mode_pill_color(app));
    let line = Line::from(vec![
        Span::styled(open.to_string(), style),
        Span::styled(label, style),
        Span::styled(close.to_string(), style),
    ]);
    frame.render_widget(Paragraph::new(line), indicator_area);
}

