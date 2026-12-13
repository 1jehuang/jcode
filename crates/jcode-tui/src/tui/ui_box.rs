//! Box drawing helpers shared by the chat cards and panels.
//!
//! The glyph set comes from `[display] box_border` so every card in the TUI
//! shares one border style. `render_rounded_box` is the historical name and
//! stays the entry point for callers, but it now resolves the configured
//! glyphs instead of hard-coding the rounded set. Use
//! [`jcode_tui_render::render_box`] directly when a caller needs an explicit
//! non-configured glyph set (tests, previews).

pub(crate) use jcode_tui_render::*;
use ratatui::prelude::{Line, Style};

/// Draw a titled box using the configured `[display] box_border` glyphs.
///
/// Delegates to `jcode_tui_render::render_box` with the style resolved from
/// config, so all card and panel call sites honor the user's choice without
/// threading a style parameter through every render path.
pub(crate) fn render_rounded_box(
    title: &str,
    content: Vec<Line<'static>>,
    max_width: usize,
    border_style: Style,
) -> Vec<Line<'static>> {
    jcode_tui_render::render_box(
        title,
        content,
        max_width,
        border_style,
        configured_box_style(),
    )
}

/// Resolve the active box glyph set from `[display] box_border`.
pub(crate) fn configured_box_style() -> jcode_tui_render::BoxStyle {
    crate::config::config().display.box_border.into()
}