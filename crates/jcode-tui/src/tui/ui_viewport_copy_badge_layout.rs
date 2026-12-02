// Purpose: Choose the wrapped line that hosts an inline copy badge.
use super::*;

/// Choose the wrapped line that hosts an inline copy badge for a copy target
/// spanning `block_start..block_end`.
///
/// Prefers the target's natural badge line (the `┌─ lang` header for code
/// blocks), but when that line is too wide to fit the badge without cutting
/// content (e.g. a full-width blockquote line), falls back to the first
/// visible line of the block with enough free width. Returns the natural line
/// when nothing fits; the caller then truncates with a visible ellipsis.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_copy_badge_line(
    preferred: usize,
    block_start: usize,
    block_end: usize,
    scroll: usize,
    visible_end: usize,
    visible_lines: &[Line<'_>],
    content_width: usize,
    reserved: usize,
) -> usize {
    let fits = |abs_line: usize| -> bool {
        if abs_line < scroll || abs_line >= visible_end {
            return false;
        }
        visible_lines
            .get(abs_line - scroll)
            .is_some_and(|line| line.width().saturating_add(reserved) <= content_width)
    };
    if fits(preferred) {
        return preferred;
    }
    (block_start.max(scroll)..block_end.min(visible_end))
        .find(|&abs_line| abs_line != preferred && fits(abs_line))
        .unwrap_or(preferred)
}

pub(crate) fn copy_badge_reserved_width(
    key: char,
    copy_badge_ui: &crate::tui::app::CopyBadgeUiState,
    now: std::time::Instant,
) -> usize {
    let mut reserved = copy_badge_shortcut_width("A");
    if copy_badge_ui.feedback_for_key(key, now).is_some() {
        // Feedback text plus the spacer between it and the shortcut badges.
        // The separator before the feedback is already counted in
        // `copy_badge_shortcut_width`.
        reserved = reserved.saturating_add(UnicodeWidthStr::width("✓ Copied! "));
    }
    reserved
}

pub(crate) fn reserve_copy_badge_margins(
    margins: &mut info_widget::Margins,
    scroll: usize,
    visible_end: usize,
    badge_assignments: &[(usize, char)],
    copy_badge_ui: &crate::tui::app::CopyBadgeUiState,
    now: std::time::Instant,
) {
    for &(badge_line, key) in badge_assignments {
        if badge_line < scroll || badge_line >= visible_end {
            continue;
        }

        let rel_idx = badge_line - scroll;
        if rel_idx >= margins.right_widths.len() {
            continue;
        }

        let reserved = copy_badge_reserved_width(key, copy_badge_ui, now) as u16;
        margins.right_widths[rel_idx] = margins.right_widths[rel_idx].saturating_sub(reserved);
    }
}
