//! Cell-accurate text and bar helpers matching `jr-ops-tui`,
//! `jcode-telemetry-dashboard`, and `jcode-tui-style`.
//!
//! Chrome never wraps: every row is clipped to its terminal-cell width with an
//! ellipsis, counting Unicode display cells.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Plain,
    Dim,
}

// jcode-tui-style default palette roles
pub const INK: Color = Color::Reset;
pub const MUTED: Color = Color::Rgb(140, 140, 140);
pub const FAINT: Color = Color::Rgb(120, 120, 120);
pub const GOOD: Color = Color::Rgb(100, 200, 100);
pub const WARN: Color = Color::Rgb(255, 200, 100);
pub const BAD: Color = Color::Rgb(255, 100, 100);
pub const BORDER: Color = Color::Rgb(100, 100, 110);
pub const ACCENT: Color = Color::Rgb(186, 139, 255);
pub const SELECTION: Color = Color::Rgb(60, 60, 80);
pub const INPUT_TINT: Color = Color::Rgb(106, 213, 222);
pub const HEADER: Color = Color::Rgb(190, 210, 235);

pub type Spans = Vec<Span<'static>>;

pub fn tone_color(t: Tone) -> Color {
    match t {
        Tone::Ok => GOOD,
        Tone::Warn => WARN,
        Tone::Bad => BAD,
        Tone::Plain => INK,
        Tone::Dim => MUTED,
    }
}

pub fn s(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(color))
}

pub fn bold(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(
        text.into(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )
}

pub fn pill(text: impl Into<String>, t: Tone) -> Spans {
    let dot = if t == Tone::Plain { "○ " } else { "● " };
    let dot_color = if t == Tone::Plain {
        FAINT
    } else {
        tone_color(t)
    };
    vec![s(dot, dot_color), s(text, tone_color(t))]
}

pub fn provider_color(provider: &str) -> Color {
    match jcode_provider_metadata::resolve_login_provider_loose(provider).map(|p| p.id) {
        Some(
            "openai" | "openai-api" | "claude" | "anthropic-api" | "google" | "gemini"
            | "gemini-api" | "antigravity",
        ) => GOOD,
        Some("openai-compatible" | "auto-import") => BAD,
        Some(_) => WARN,
        None if provider.trim().is_empty() || provider == "-" => MUTED,
        None => BAD,
    }
}

/// A counter may reach u64::MAX or briefly exceed its sampled total.
pub fn percentage(part: u64, total: u64) -> Option<u8> {
    (100 * u128::from(part.min(total)))
        .checked_div(u128::from(total))
        .map(|pct| pct as u8)
}

#[test]
fn percentages_are_bounded_even_for_large_or_missing_totals() {
    assert_eq!(percentage(0, 0), None);
    assert_eq!(percentage(9, 8), Some(100));
    assert_eq!(percentage(1, 3), Some(33));
    assert_eq!(percentage(u64::MAX, u64::MAX), Some(100));
}

pub fn health_color(pct: u8) -> Color {
    match pct {
        0..=20 => BAD,
        21..=50 => WARN,
        _ => GOOD,
    }
}

/// Limit/health bar matching jcode info_widget thresholds and glyphs.
pub fn limit_bar(ok_pct: u8, cells: usize) -> Spans {
    let pct = ok_pct.min(100);
    let color = health_color(pct);
    let filled = ((pct as usize) * cells + 50) / 100;
    let filled = filled.min(cells);
    let empty = cells.saturating_sub(filled);
    vec![
        s("█".repeat(filled), color),
        s("░".repeat(empty), FAINT),
        s(format!(" {pct}%"), color),
    ]
}

pub fn clip_str(text: &str, max_cells: usize) -> String {
    if max_cells == 0 {
        return String::new();
    }
    // Prompts and paths are often much longer than the displayed column.
    // For printable ASCII we only need to copy the visible prefix.
    if text.is_ascii()
        && !text
            .as_bytes()
            .iter()
            .take(max_cells)
            .any(u8::is_ascii_control)
    {
        if text.len() <= max_cells {
            return text.to_owned();
        }
        let mut out = String::with_capacity(max_cells + 2);
        out.push_str(&text[..max_cells - 1]);
        out.push('…');
        return out;
    }
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if UnicodeWidthStr::width(clean.as_str()) <= max_cells {
        return clean;
    }
    if max_cells == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let budget = max_cells - 1;
    for ch in clean.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

pub fn pad_str(text: &str, cells: usize) -> String {
    let mut out = clip_str(text, cells);
    let width = UnicodeWidthStr::width(out.as_str());
    out.push_str(&" ".repeat(cells.saturating_sub(width)));
    out
}

#[test]
fn clipped_previews_keep_cell_width_and_sanitize_controls() {
    assert_eq!(pad_str("ab", 4), "ab  ");
    assert_eq!(pad_str("界a", 4), "界a ");
    assert_eq!(pad_str("界界界", 4), "界… ");
    assert_eq!(clip_str("abc", 0), "");
    assert_eq!(clip_str("abc", 1), "…");
    assert_eq!(clip_str("abc", 3), "abc");
    assert_eq!(clip_str(&"ab".repeat(4096), 5), "abab…");
    assert_eq!(clip_str("a\nbc", 3), "a …");
    assert_eq!(clip_str("界abc", 4), "界a…");
}

/// Fit spans into a single visual row of at most `max_cells`, clipping with `…`.
pub fn fit_line(spans: Spans, max_cells: usize) -> Line<'static> {
    if max_cells == 0 {
        return Line::default();
    }
    let total: usize = spans
        .iter()
        .map(|sp| UnicodeWidthStr::width(sp.content.as_ref()))
        .sum();
    if total <= max_cells {
        return Line::from(spans);
    }
    let mut out: Spans = Vec::new();
    let mut used = 0usize;
    let budget = max_cells.saturating_sub(1);
    for sp in spans {
        let clean: String = sp
            .content
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let w = UnicodeWidthStr::width(clean.as_str());
        if used + w <= budget {
            out.push(Span::styled(clean, sp.style));
            used += w;
        } else {
            let mut partial = String::new();
            for ch in clean.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + cw > budget {
                    break;
                }
                partial.push(ch);
                used += cw;
            }
            if !partial.is_empty() {
                out.push(Span::styled(partial, sp.style));
            }
            out.push(s("…", MUTED));
            break;
        }
    }
    Line::from(out)
}

pub fn fmt_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}
