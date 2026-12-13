#![deny(unsafe_code)]
pub mod chrome;
pub mod layout;
pub mod memory_tiles;
pub mod swarm_gallery;
pub mod swarm_tiles;

use ratatui::prelude::{Line, Span, Style};

/// Glyph set used to draw a box's corners and side rails.
///
/// Field order is `(top_left, top_right, bottom_left, bottom_right, horizontal, vertical)`.
/// [`BoxGlyphs::rounded`] reproduces the historical `render_rounded_box` output byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxGlyphs {
    pub top_left: &'static str,
    pub top_right: &'static str,
    pub bottom_left: &'static str,
    pub bottom_right: &'static str,
    pub horizontal: &'static str,
    pub vertical: &'static str,
}

impl BoxGlyphs {
    pub const fn rounded() -> Self {
        Self {
            top_left: "╭",
            top_right: "╮",
            bottom_left: "╰",
            bottom_right: "╯",
            horizontal: "─",
            vertical: "│",
        }
    }

    pub const fn square() -> Self {
        Self {
            top_left: "┌",
            top_right: "┐",
            bottom_left: "└",
            bottom_right: "┘",
            horizontal: "─",
            vertical: "│",
        }
    }

    pub const fn heavy() -> Self {
        Self {
            top_left: "┏",
            top_right: "┓",
            bottom_left: "┗",
            bottom_right: "┛",
            horizontal: "━",
            vertical: "┃",
        }
    }
}

impl From<jcode_config_types::BoxBorderStyle> for BoxGlyphs {
    fn from(style: jcode_config_types::BoxBorderStyle) -> Self {
        use jcode_config_types::BoxBorderStyle;
        match style {
            BoxBorderStyle::Rounded => Self::rounded(),
            BoxBorderStyle::Square => Self::square(),
            BoxBorderStyle::Heavy => Self::heavy(),
        }
    }
}

/// Corner/rail glyph set for the box. Defaults to the historical rounded
/// set, so existing callers produce byte-identical output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxStyle {
    glyphs: BoxGlyphs,
}

impl Default for BoxStyle {
    fn default() -> Self {
        Self::rounded()
    }
}

impl BoxStyle {
    pub const fn new(glyphs: BoxGlyphs) -> Self {
        Self { glyphs }
    }

    pub const fn rounded() -> Self {
        Self::new(BoxGlyphs::rounded())
    }

    pub const fn square() -> Self {
        Self::new(BoxGlyphs::square())
    }

    pub const fn heavy() -> Self {
        Self::new(BoxGlyphs::heavy())
    }

    pub const fn glyphs(&self) -> &BoxGlyphs {
        &self.glyphs
    }
}

impl From<BoxGlyphs> for BoxStyle {
    fn from(glyphs: BoxGlyphs) -> Self {
        Self::new(glyphs)
    }
}

impl From<jcode_config_types::BoxBorderStyle> for BoxStyle {
    fn from(style: jcode_config_types::BoxBorderStyle) -> Self {
        Self::new(style.into())
    }
}

pub fn render_rounded_box(
    title: &str,
    content: Vec<Line<'static>>,
    max_width: usize,
    border_style: Style,
) -> Vec<Line<'static>> {
    render_box(title, content, max_width, border_style, BoxStyle::default())
}

/// Box renderer that takes the glyph set explicitly.
///
/// [`render_rounded_box`] delegates here with [`BoxStyle::rounded`], so the two
/// stay byte-for-byte compatible and only one implementation needs maintaining.
pub fn render_box(
    title: &str,
    content: Vec<Line<'static>>,
    max_width: usize,
    border_style: Style,
    box_style: BoxStyle,
) -> Vec<Line<'static>> {
    if content.is_empty() || max_width < 6 {
        return Vec::new();
    }

    let glyphs = box_style.glyphs();

    let max_content_width = content
        .iter()
        .map(|line| line.width())
        .max()
        .unwrap_or(0)
        .min(max_width.saturating_sub(4));

    let truncated_title = truncate_line_with_ellipsis_to_width(
        &Line::from(Span::raw(format!(" {} ", title))),
        max_width.saturating_sub(2).max(1),
    );
    let title_text = line_plain_text(&truncated_title);
    let title_len = truncated_title.width();
    let box_content_width = max_content_width.max(title_len.saturating_sub(2));

    if box_content_width < 6 {
        return Vec::new();
    }

    let box_width = box_content_width + 4;
    let border_chars = box_width.saturating_sub(title_len + 2);
    let left_border = glyphs.horizontal.repeat(border_chars / 2);
    let right_border = glyphs.horizontal.repeat(border_chars - border_chars / 2);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let top_border = format!(
        "{}{}{}{}{}",
        glyphs.top_left, left_border, title_text, right_border, glyphs.top_right
    );
    lines.push(Line::from(Span::styled(top_border, border_style)));

    for line in content {
        let truncated = truncate_line_to_width(&line, box_content_width);
        let padding = box_content_width.saturating_sub(truncated.width());
        let mut spans: Vec<Span<'static>> = Vec::new();
        spans.push(Span::styled(format!("{} ", glyphs.vertical), border_style));
        spans.extend(truncated.spans);
        if padding > 0 {
            spans.push(Span::raw(" ".repeat(padding)));
        }
        spans.push(Span::styled(format!(" {}", glyphs.vertical), border_style));
        lines.push(Line::from(spans));
    }

    let bottom_rail = glyphs.horizontal.repeat(box_width.saturating_sub(2));
    let bottom_border = format!(
        "{}{}{}",
        glyphs.bottom_left, bottom_rail, glyphs.bottom_right
    );
    lines.push(Line::from(Span::styled(bottom_border, border_style)));

    lines
}

pub fn truncate_line_to_width(line: &Line<'static>, width: usize) -> Line<'static> {
    if width == 0 {
        return Line::from("");
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut remaining = width;
    for span in &line.spans {
        if remaining == 0 {
            break;
        }
        let text = span.content.as_ref();
        let span_width = unicode_width::UnicodeWidthStr::width(text);
        if span_width <= remaining {
            spans.push(span.clone());
            remaining -= span_width;
        } else {
            let mut clipped = String::new();
            let mut used = 0;
            for ch in text.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + cw > remaining {
                    break;
                }
                clipped.push(ch);
                used += cw;
            }
            if !clipped.is_empty() {
                spans.push(Span::styled(clipped, span.style));
            }
            remaining = 0;
        }
    }

    if spans.is_empty() {
        Line::from("")
    } else {
        Line::from(spans)
    }
}

pub fn truncate_line_with_ellipsis_to_width(line: &Line<'static>, width: usize) -> Line<'static> {
    if width == 0 {
        return Line::from("");
    }
    if line.width() <= width {
        return line.clone();
    }
    if width == 1 {
        return Line::from(Span::raw("…")).style(line.style);
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut remaining = width.saturating_sub(1);
    let mut ellipsis_style = Style::default();

    for span in &line.spans {
        if remaining == 0 {
            break;
        }
        let text = span.content.as_ref();
        let span_width = unicode_width::UnicodeWidthStr::width(text);
        if span_width <= remaining {
            spans.push(span.clone());
            remaining -= span_width;
            ellipsis_style = span.style;
        } else {
            let mut clipped = String::new();
            let mut used = 0;
            for ch in text.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + cw > remaining {
                    break;
                }
                clipped.push(ch);
                used += cw;
            }
            if !clipped.is_empty() {
                spans.push(Span::styled(clipped, span.style));
                ellipsis_style = span.style;
            }
            break;
        }
    }

    spans.push(Span::styled("…", ellipsis_style));
    let mut truncated = Line::from(spans).style(line.style);
    truncated.alignment = line.alignment;
    truncated
}

pub fn truncate_line_preserving_suffix_to_width(
    prefix: &Line<'static>,
    suffix: &Line<'static>,
    width: usize,
) -> Line<'static> {
    if width == 0 {
        return Line::from("");
    }

    if suffix.width() == 0 {
        return truncate_line_with_ellipsis_to_width(prefix, width);
    }

    let mut combined_spans = prefix.spans.clone();
    combined_spans.extend(suffix.spans.clone());
    let mut combined = Line::from(combined_spans);
    combined.alignment = prefix.alignment;
    if combined.width() <= width {
        return combined;
    }

    let suffix_width = suffix.width();
    if suffix_width >= width {
        let mut truncated = truncate_line_with_ellipsis_to_width(suffix, width);
        truncated.alignment = prefix.alignment;
        return truncated;
    }

    let prefix_budget = width.saturating_sub(suffix_width);
    let mut prefix_part = truncate_line_with_ellipsis_to_width(prefix, prefix_budget);
    prefix_part.spans.extend(suffix.spans.clone());
    prefix_part.alignment = prefix.alignment;
    prefix_part
}

pub fn line_plain_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>()
}
