//! Left-pinned serverless session badge for the overscroll status line.

use super::overscroll_truncate_label;
use crate::tui::color_support::rgb;
use ratatui::{prelude::*, widgets::Paragraph};

/// Split a serverless machine label out of the right-aligned facts. Serverless
/// sessions get a badge pinned to the left edge so it reads as a session mode
/// rather than one more fact. Returns `(machine fact, serverless label)`.
pub(super) fn split_machine(machine: Option<String>) -> (Option<String>, Option<String>) {
    match machine {
        Some(m) if m.to_ascii_lowercase().starts_with("serverless") => (None, Some(m)),
        other => (other, None),
    }
}

/// Draw the badge at the left edge of `area` and return the remaining area.
pub(super) fn render(frame: &mut Frame, label: &str, area: Rect, route_width: usize) -> Rect {
    let width = usize::from(area.width);
    let room = width.saturating_sub(route_width + 2);
    let badge = overscroll_serverless_badge(label, room.min(width / 3));
    let badge_width = badge.iter().map(|s| s.width()).sum::<usize>() as u16;
    if badge_width == 0 || badge_width >= area.width {
        return area;
    }
    let badge_area = Rect {
        width: badge_width,
        ..area
    };
    frame.render_widget(Paragraph::new(Line::from(badge)), badge_area);
    let gap = badge_width + 2;
    Rect {
        x: area.x + gap.min(area.width),
        width: area.width.saturating_sub(gap),
        ..area
    }
}

/// Left-pinned "☁ serverless" badge, shortened to just the icon when narrow.
fn overscroll_serverless_badge(label: &str, max_width: usize) -> Vec<Span<'static>> {
    let icon = Style::default().fg(rgb(142, 134, 178));
    let text = Style::default().fg(rgb(162, 154, 194));
    if max_width == 0 {
        return Vec::new();
    }
    let room = max_width.saturating_sub(2);
    if room < "serverless".len() {
        return vec![Span::styled("☁", icon)];
    }
    vec![
        Span::styled("☁ ", icon),
        Span::styled(overscroll_truncate_label(label, room), text),
    ]
}
