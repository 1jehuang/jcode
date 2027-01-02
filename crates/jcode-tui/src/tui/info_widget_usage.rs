use super::frame::{self, Framed};
use super::{InfoWidgetData, UsageInfo, UsageProvider};
use crate::tui::color_support::rgb;
use ratatui::prelude::*;
use unicode_width::UnicodeWidthStr;

pub(crate) fn compact_usage_rows(
    info: &UsageInfo,
    width: u16,
    display_used: bool,
    session_avg_tok_s: Option<f32>,
) -> Vec<Line<'static>> {
    render_usage_compact(info, width, display_used, session_avg_tok_s)
        .into_iter()
        .map(|line| jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, width as usize))
        .collect()
}

/// Border layout: `Claude limits` top-left with one bar per window in the
/// body; cost-based providers put the dollar total on the top border.
pub(super) fn render_usage_widget(data: &InfoWidgetData, inner: Rect) -> Framed {
    let Some(info) = &data.usage_info else {
        return Framed::default();
    };
    if info.limit_reached {
        let label = info.provider.label();
        let title = if label.is_empty() {
            frame::label("Limits")
        } else {
            frame::label(format!("{} limits", label))
        };
        return with_account_hint(
            Framed::body(vec![usage_limit_reached_line()])
                .title(title)
                .footer(frame::dim(
                    info.five_hour_resets_at
                        .as_deref()
                        .or(info.seven_day_resets_at.as_deref())
                        .map(|reset| format!("Reset {}", crate::usage::format_reset_time(reset)))
                        .unwrap_or_else(|| "reset unknown".into()),
                )),
            info,
        );
    }
    if !info.should_render() {
        return if matches!(info.provider, UsageProvider::Anthropic) {
            with_account_hint(
                Framed::body(vec![Line::from("Usage unavailable")])
                    .title(frame::label("Anthropic limits"))
                    .footer(frame::dim("refresh pending/failed")),
                info,
            )
        } else {
            Framed::default()
        };
    }

    match info.provider {
        UsageProvider::Copilot | UsageProvider::CostBased => {
            let title: Line<'static> = if info.provider == UsageProvider::Copilot {
                Line::from(frame::label("Copilot tokens"))
            } else {
                Line::from(vec![
                    Span::styled("💰 ", Style::default().fg(rgb(140, 180, 255))),
                    Span::styled(
                        format!("${:.4}", info.total_cost),
                        Style::default().fg(rgb(180, 180, 190)).bold(),
                    ),
                ])
            };
            let footer = info.token_caveat().map(str::to_owned).unwrap_or_else(|| {
                if info.provider == UsageProvider::Copilot {
                    token_output_share(info)
                } else {
                    cost_rate(info)
                }
            });
            Framed::body(vec![token_line(info, inner.width, None)])
                .title(title)
                .footer(frame::dim(footer))
        }
        _ => {
            let five_hr_used = (info.five_hour * 100.0).round().clamp(0.0, 100.0) as u8;
            let seven_day_used = (info.seven_day * 100.0).round().clamp(0.0, 100.0) as u8;
            let five_hr_left = 100u8.saturating_sub(five_hr_used);
            let seven_day_left = 100u8.saturating_sub(seven_day_used);

            let five_hr_reset = info
                .five_hour_resets_at
                .as_deref()
                .map(crate::usage::format_reset_time);
            let seven_day_reset = info
                .seven_day_resets_at
                .as_deref()
                .map(crate::usage::format_reset_time);

            let mut lines = Vec::new();
            let label = info.provider.label();
            let title = if label.is_empty() {
                frame::label("Limits")
            } else {
                frame::label(format!("{} limits", label))
            };
            if let Some(primary_label) = info.primary_limit_label.as_deref() {
                lines.push(render_labeled_bar(
                    primary_label,
                    five_hr_used,
                    five_hr_left,
                    five_hr_reset.as_deref(),
                    inner.width,
                    data.usage_display_used,
                ));
            }
            if let Some(secondary_label) = info.secondary_limit_label.as_deref() {
                lines.push(render_labeled_bar(
                    secondary_label,
                    seven_day_used,
                    seven_day_left,
                    seven_day_reset.as_deref(),
                    inner.width,
                    data.usage_display_used,
                ));
            }
            if let Some(spark_usage) = info.spark {
                let spark_used = (spark_usage * 100.0).round().clamp(0.0, 100.0) as u8;
                let spark_left = 100u8.saturating_sub(spark_used);
                let spark_reset = info
                    .spark_resets_at
                    .as_deref()
                    .map(crate::usage::format_reset_time);
                lines.push(render_labeled_bar(
                    "Spark",
                    spark_used,
                    spark_left,
                    spark_reset.as_deref(),
                    inner.width,
                    data.usage_display_used,
                ));
            }
            with_account_hint(
                Framed::body(lines)
                    .title(title)
                    .footer(frame::dim("▰ used")),
                info,
            )
        }
    }
}

/// Masked account email on the bottom-right border. The top border already
/// holds the provider title, and the usual ~29-column widget cannot fit both;
/// the lone footer slot truncates with an ellipsis instead of wrapping.
fn with_account_hint(mut framed: Framed, info: &UsageInfo) -> Framed {
    match info.account_hint.as_deref().filter(|hint| !hint.is_empty()) {
        Some(hint) => {
            framed.footer = None;
            framed.footer_right(frame::dim(hint.to_string()))
        }
        None => framed,
    }
}

/// The standalone widget has a footer for the caveat. In a narrow overview put
/// it first so truncation never makes a partial report look complete.
fn token_line(info: &UsageInfo, width: u16, caveat: Option<&str>) -> Line<'static> {
    let width = usize::from(width);
    let count = |tokens| {
        if info.tokens_partial && tokens == 0 {
            "?".to_owned()
        } else {
            format_tokens(tokens)
        }
    };
    let input = count(info.input_tokens);
    let output = count(info.output_tokens);
    let counts = format!("{input} in + {output} out");
    let text = match caveat {
        Some(note) if note.width() + 3 + counts.width() <= width => format!("{counts} · {note}"),
        Some(note) => {
            let pair = format!("↑{input} ↓{output}");
            let label = if note.width() + 1 + pair.width() <= width {
                note
            } else if info.tokens_partial {
                "partial"
            } else {
                "price?"
            };
            format!("{label} {pair}")
        }
        None if counts.width() > width => format!("↑{input} ↓{output}"),
        None => counts,
    };
    let line = Line::from(Span::styled(text, Style::default().fg(rgb(140, 140, 150))));
    jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, width)
}

fn token_output_share(info: &UsageInfo) -> String {
    let total = info.input_tokens as f64 + info.output_tokens as f64;
    if total == 0.0 {
        "no tokens yet".into()
    } else {
        format!("{:.0}% output", info.output_tokens as f64 / total * 100.0)
    }
}

fn cost_rate(info: &UsageInfo) -> String {
    let total = info.input_tokens as f64 + info.output_tokens as f64;
    if total > 0.0 && info.total_cost.is_finite() {
        format!("${:.4}/1K avg", f64::from(info.total_cost) / total * 1000.0)
    } else {
        "avg n/a".into()
    }
}

fn usage_limit_reached_line() -> Line<'static> {
    Line::from(Span::styled(
        "Usage limit reached",
        Style::default().fg(rgb(255, 190, 80)).bold(),
    ))
}

fn usage_unavailable_line() -> Line<'static> {
    Line::from(Span::styled(
        "Usage unavailable (refresh pending or failed)",
        Style::default().fg(rgb(255, 190, 80)),
    ))
}

pub(super) fn render_usage_compact(
    info: &UsageInfo,
    width: u16,
    usage_display_used: bool,
    session_avg_tok_s: Option<f32>,
) -> Vec<Line<'static>> {
    if info.limit_reached {
        // The standalone widget's footer carries the reset time; keep that
        // fact in the compact row so the Overview does not lose it.
        let mut lines = vec![usage_limit_reached_line()];
        if let Some(reset) = info
            .five_hour_resets_at
            .as_deref()
            .or(info.seven_day_resets_at.as_deref())
        {
            lines.push(Line::from(Span::styled(
                format!("Reset {}", crate::usage::format_reset_time(reset)),
                Style::default().fg(rgb(140, 140, 150)),
            )));
        }
        if let Some(hint) = info.account_hint.as_deref().filter(|hint| !hint.is_empty()) {
            lines.push(Line::from(frame::dim(hint.to_string())));
        }
        return lines;
    }
    if !info.should_render() {
        return if matches!(info.provider, UsageProvider::Anthropic) {
            vec![usage_unavailable_line()]
        } else {
            Vec::new()
        };
    }

    // A partial or unpriced report must never look complete after
    // truncation, so the caveat rides first on its own row.
    if info.token_caveat().is_some() {
        return vec![token_line(info, width, info.token_caveat())];
    }
    if matches!(info.provider, UsageProvider::CostBased) {
        let mut text = format!(
            "${:.4} · {} in + {} out",
            info.total_cost,
            format_tokens(info.input_tokens),
            format_tokens(info.output_tokens)
        );
        // Session avg tok/s rides the same row when the budget fits;
        // chrome must not wrap, so drop it instead of truncating mid-word.
        if let Some(part) = session_avg_tok_s
            .filter(|tps| tps.is_finite() && *tps > 0.0)
            .map(|tps| format!(" · {tps:.0} avg tok/s"))
            .filter(|part| {
                UnicodeWidthStr::width(text.as_str()) + UnicodeWidthStr::width(part.as_str())
                    <= usize::from(width)
            })
        {
            text.push_str(&part);
        }
        return vec![Line::from(vec![Span::styled(
            text,
            Style::default().fg(rgb(140, 140, 150)),
        )])];
    }

    // Copilot has no quota bars; the token counts are the whole fact, and
    // folding UsageLimits into the overview must not hide them.
    if matches!(info.provider, UsageProvider::Copilot) {
        let line = Line::from(vec![
            Span::styled("Copilot: ", Style::default().fg(rgb(180, 180, 190)).bold()),
            Span::styled(
                format!(
                    "{} in + {} out",
                    format_tokens(info.input_tokens),
                    format_tokens(info.output_tokens)
                ),
                Style::default().fg(rgb(140, 140, 150)),
            ),
        ]);
        let fitted = frame::fit(&line, usize::from(width))
            .unwrap_or_else(|| Line::from(Span::styled("", Style::default())));
        return vec![fitted];
    }

    let five_hr_used = (info.five_hour * 100.0).round().clamp(0.0, 100.0) as u8;
    let seven_day_used = (info.seven_day * 100.0).round().clamp(0.0, 100.0) as u8;
    let five_hr_left = 100u8.saturating_sub(five_hr_used);
    let seven_day_left = 100u8.saturating_sub(seven_day_used);
    let five_hr_reset = info
        .five_hour_resets_at
        .as_deref()
        .map(crate::usage::format_reset_time);
    let seven_day_reset = info
        .seven_day_resets_at
        .as_deref()
        .map(crate::usage::format_reset_time);

    let mut lines = Vec::new();
    let label = info.provider.label();
    if !label.is_empty() {
        let mut header = format!("{} limits", label);
        if let Some(hint) = info.account_hint.as_deref().filter(|hint| !hint.is_empty()) {
            let with_hint = format!("{header} · {hint}");
            // Chrome must not wrap: keep the hint only when the row fits.
            if UnicodeWidthStr::width(with_hint.as_str()) <= usize::from(width) {
                header = with_hint;
            }
        }
        lines.push(Line::from(vec![Span::styled(
            header,
            Style::default()
                .fg(rgb(140, 140, 150))
                .add_modifier(ratatui::style::Modifier::DIM),
        )]));
    }
    if let Some(primary_label) = info.primary_limit_label.as_deref() {
        lines.push(render_labeled_bar(
            primary_label,
            five_hr_used,
            five_hr_left,
            five_hr_reset.as_deref(),
            width,
            usage_display_used,
        ));
    }
    if let Some(secondary_label) = info.secondary_limit_label.as_deref() {
        lines.push(render_labeled_bar(
            secondary_label,
            seven_day_used,
            seven_day_left,
            seven_day_reset.as_deref(),
            width,
            usage_display_used,
        ));
    }
    if let Some(spark_usage) = info.spark {
        let spark_used = (spark_usage * 100.0).round().clamp(0.0, 100.0) as u8;
        let spark_left = 100u8.saturating_sub(spark_used);
        let spark_reset = info
            .spark_resets_at
            .as_deref()
            .map(crate::usage::format_reset_time);
        lines.push(render_labeled_bar(
            "Spark",
            spark_used,
            spark_left,
            spark_reset.as_deref(),
            width,
            usage_display_used,
        ));
    }
    lines
}

const LABEL_WIDTH: usize = 7;
/// Card bars stop growing here so every card on screen uses the same bar
/// length instead of each stretching to its own label column.
const CARD_MAX_BAR_WIDTH: usize = 16;

/// The same limit bar and percentage as the widget, without its label column.
pub(crate) fn render_inline_limit_bar(
    left_pct: u8,
    cells: u16,
    display_used: bool,
) -> Vec<Span<'static>> {
    let left_pct = left_pct.min(100);
    let suffix_width = if display_used {
        format!(" {}% used", 100 - left_pct).len()
    } else {
        format!(" {left_pct}% left").len()
    } as u16;
    render_labeled_bar(
        "",
        100 - left_pct,
        left_pct,
        None,
        LABEL_WIDTH as u16 + cells.min(12) + suffix_width,
        display_used,
    )
    .spans
    .into_iter()
    .skip(1)
    .collect()
}

pub(crate) fn render_labeled_bar(
    label: &str,
    used_pct: u8,
    left_pct: u8,
    reset_time: Option<&str>,
    width: u16,
    usage_display_used: bool,
) -> Line<'static> {
    LimitBar {
        label,
        label_column: LABEL_WIDTH,
        used_pct,
        left_pct,
        reset_time,
        width,
        display_used: usage_display_used,
        columns: None,
    }
    .render()
}

/// Color for a limit with `left_pct` remaining, shared by every usage bar.
pub(crate) fn limit_color(left_pct: u8) -> Color {
    if left_pct <= 20 {
        rgb(255, 100, 100)
    } else if left_pct <= 50 {
        rgb(255, 200, 100)
    } else {
        rgb(100, 200, 100)
    }
}

/// One usage limit bar. Every usage indicator renders through this so the
/// glyphs, colors, and used/left convention stay identical everywhere.
pub(crate) struct LimitBar<'a> {
    pub label: &'a str,
    /// Cells reserved for the label, including the gap before the bar.
    pub label_column: usize,
    pub used_pct: u8,
    pub left_pct: u8,
    pub reset_time: Option<&'a str>,
    pub width: u16,
    pub display_used: bool,
    /// Card layout: `Some(cells)` reserves a countdown column of that width
    /// (0 drops countdowns), right-aligns the percentage, dims the countdown,
    /// and lets the bar grow, so stacked rows form aligned columns. `None`
    /// keeps the widget's compact wording.
    pub columns: Option<usize>,
}

impl LimitBar<'_> {
    pub(crate) fn render(&self) -> Line<'static> {
        let Self {
            label,
            label_column,
            used_pct,
            left_pct,
            reset_time,
            width,
            display_used: usage_display_used,
            columns,
        } = *self;
        let color = limit_color(left_pct);

        const MIN_BAR_WIDTH: usize = 4;

        let (display_pct, display_word) = if usage_display_used {
            (used_pct, "used")
        } else {
            (left_pct, "left")
        };
        if let Some(countdown_column) = columns {
            let percentage = format!(" {display_pct:>3}% {display_word}");
            let countdown = match reset_time {
                Some(reset) if countdown_column > 0 => format!("  ↻ {reset}"),
                _ => String::new(),
            };
            let reserved = UnicodeWidthStr::width(percentage.as_str())
                + countdown_column.max(UnicodeWidthStr::width(countdown.as_str()));
            let label_width = label_column.min(usize::from(width).saturating_sub(reserved));
            let bar_width = usize::from(width)
                .saturating_sub(label_width + reserved)
                .min(CARD_MAX_BAR_WIDTH);
            return bar_line(
                label,
                label_width,
                used_pct,
                bar_width,
                color,
                vec![
                    Span::styled(percentage, Style::default().fg(color)),
                    Span::styled(countdown, Style::default().fg(rgb(110, 110, 125))),
                ],
            );
        }

        let percentage_suffix = format!(" {}% {}", display_pct, display_word);
        let budget = usize::from(width).saturating_sub(label_column + MIN_BAR_WIDTH);
        let suffix = if let Some(reset) = reset_time {
            let full = format!("{percentage_suffix} · {reset}");
            if UnicodeWidthStr::width(full.as_str()) <= budget {
                full
            } else if left_pct == 0 {
                // On narrow rows the reset matters more than a zero balance.
                format!(" resets {reset}")
            } else {
                percentage_suffix
            }
        } else {
            percentage_suffix
        };
        let suffix_width = UnicodeWidthStr::width(suffix.as_str());
        let label_width = label_column.min(usize::from(width).saturating_sub(suffix_width));
        let bar_width = usize::from(width)
            .saturating_sub(label_width + suffix_width)
            .min(12);
        bar_line(
            label,
            label_width,
            used_pct,
            bar_width,
            color,
            vec![Span::styled(suffix, Style::default().fg(color))],
        )
    }
}

fn bar_line(
    label: &str,
    label_width: usize,
    used_pct: u8,
    bar_width: usize,
    color: Color,
    suffix: Vec<Span<'static>>,
) -> Line<'static> {
    let filled = ((used_pct as f32 / 100.0) * bar_width as f32).round() as usize;
    let filled = filled.min(bar_width);
    let empty = bar_width.saturating_sub(filled);

    let mut visible_label = String::new();
    let mut visible_cells = 0;
    for ch in label.chars() {
        let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if visible_cells + cells > label_width {
            break;
        }
        visible_label.push(ch);
        visible_cells += cells;
    }
    let padded_label = format!(
        "{visible_label}{}",
        " ".repeat(label_width.saturating_sub(visible_cells))
    );

    let mut spans = vec![
        Span::styled(padded_label, Style::default().fg(rgb(140, 140, 150))),
        Span::styled("▰".repeat(filled), Style::default().fg(color)),
        Span::styled("▱".repeat(empty), Style::default().fg(rgb(50, 50, 60))),
    ];
    spans.extend(suffix.into_iter().filter(|span| !span.content.is_empty()));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_limit_bar_reuses_widget_colors_and_compacts_without_bar() {
        for (left, expected_color) in [
            (100, rgb(100, 200, 100)),
            (51, rgb(100, 200, 100)),
            (50, rgb(255, 200, 100)),
            (21, rgb(255, 200, 100)),
            (20, rgb(255, 100, 100)),
            (0, rgb(255, 100, 100)),
        ] {
            for used in [false, true] {
                let spans = render_inline_limit_bar(left, 4, used);
                assert_eq!(
                    spans[0].content.chars().count() + spans[1].content.chars().count(),
                    4
                );
                assert_eq!(spans[0].style.fg, Some(expected_color));
                assert_eq!(spans[2].style.fg, Some(expected_color));
                let compact = render_inline_limit_bar(left, 0, used);
                assert!(compact[0].content.is_empty() && compact[1].content.is_empty());
                assert_eq!(compact[2], spans[2]);
            }
        }
    }

    #[test]
    fn usage_footer_metadata_covers_provider_paths() {
        for provider in [
            UsageProvider::Anthropic,
            UsageProvider::Copilot,
            UsageProvider::CostBased,
        ] {
            let data = InfoWidgetData {
                usage_info: Some(UsageInfo {
                    provider,
                    available: true,
                    primary_limit_label: Some("5-hour".into()),
                    input_tokens: 3000,
                    output_tokens: 1000,
                    total_cost: 0.04,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let card = render_usage_widget(&data, Rect::new(0, 0, 40, 3));
            assert!(card.footer.is_some());
        }
        let info = UsageInfo {
            input_tokens: 3000,
            output_tokens: 1000,
            total_cost: 0.04,
            ..Default::default()
        };
        assert_eq!(cost_rate(&info), "$0.0100/1K avg");
        assert_eq!(token_output_share(&info), "25% output");
        assert_eq!(cost_rate(&UsageInfo::default()), "avg n/a");
        for (available, limit_reached) in [(false, false), (true, true)] {
            let data = InfoWidgetData {
                usage_info: Some(UsageInfo {
                    provider: UsageProvider::Anthropic,
                    available,
                    limit_reached,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert!(
                render_usage_widget(&data, Rect::new(0, 0, 40, 3))
                    .footer
                    .is_some()
            );
        }
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn partial_copilot_tokens_do_not_imply_a_cost_or_output_share() {
        let info = UsageInfo {
            provider: UsageProvider::Copilot,
            available: true,
            tokens_partial: true,
            input_tokens: 42,
            ..Default::default()
        };
        let rows = render_usage_compact(&info, 40, false, None);
        assert_eq!(rows.len(), 1);
        assert_eq!(line_text(&rows[0]), "42 in + ? out · partial tokens");
        let data = InfoWidgetData {
            usage_info: Some(info),
            ..Default::default()
        };
        let card = render_usage_widget(&data, Rect::new(0, 0, 27, 1));
        assert_eq!(line_text(card.footer.as_ref().unwrap()), "partial tokens");
    }

    #[test]
    fn usage_bar_shows_reset_countdown_before_exhaustion() {
        let text = line_text(&render_labeled_bar(
            "5-hour",
            38,
            62,
            Some("4h 5m"),
            40,
            false,
        ));

        assert!(text.contains("62% left · 4h 5m"));
        assert!(UnicodeWidthStr::width(text.as_str()) <= 40);
    }

    #[test]
    fn usage_bar_keeps_wording_unambiguous_within_narrow_width() {
        let text = line_text(&render_labeled_bar(
            "Weekly",
            19,
            81,
            Some("1d 4h"),
            23,
            true,
        ));

        assert!(text.contains("19% used"));
        assert!(!text.contains("1d 4h"));
        assert!(UnicodeWidthStr::width(text.as_str()) <= 23);
        assert!(text.contains('▰') || text.contains('▱'));
    }

    #[test]
    fn used_wording_does_not_change_remaining_budget_color_thresholds() {
        let left = render_labeled_bar("5-hour", 85, 15, None, 24, false);
        let used = render_labeled_bar("5-hour", 85, 15, None, 24, true);

        assert!(line_text(&left).contains("15% left"));
        assert!(line_text(&used).contains("85% used"));
        assert_eq!(left.spans[1].style.fg, Some(rgb(255, 100, 100)));
        assert_eq!(used.spans[1].style.fg, left.spans[1].style.fg);
    }

    #[test]
    fn exhausted_usage_bar_preserves_resets_wording_and_width() {
        let text = line_text(&render_labeled_bar("5-hour", 100, 0, Some("12m"), 24, true));

        assert!(text.contains("resets 12m"));
        assert!(!text.contains("0% left"));
        assert!(!text.contains("100% used"));
        assert!(UnicodeWidthStr::width(text.as_str()) <= 24);
    }

    #[test]
    fn unavailable_anthropic_usage_is_explicit_not_silently_hidden() {
        let info = UsageInfo {
            provider: UsageProvider::Anthropic,
            available: false,
            ..Default::default()
        };

        let text = render_usage_compact(&info, 50, false, None)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Usage unavailable"));
    }

    #[test]
    fn copilot_usage_compact_keeps_token_counts_inline() {
        // Without this arm the overview shows a bare `Copilot limits` header
        // with no data under it, hiding the only usage fact a Copilot session has.
        let info = UsageInfo {
            provider: UsageProvider::Copilot,
            input_tokens: 12_000,
            output_tokens: 3_400,
            available: true,
            ..Default::default()
        };

        let lines = render_usage_compact(&info, 40, false, None);
        assert_eq!(lines.len(), 1);
        let text = line_text(&lines[0]);
        assert!(text.contains("Copilot: 12.0K in + 3.4K out"), "{text}");
        assert!(UnicodeWidthStr::width(text.as_str()) <= 40);

        // The row truncates instead of wrapping at pocket widths.
        let narrow = render_usage_compact(&info, 20, false, None);
        assert_eq!(narrow.len(), 1);
        let narrow_text = line_text(&narrow[0]);
        assert!(
            UnicodeWidthStr::width(narrow_text.as_str()) <= 20,
            "{narrow_text}"
        );
    }

    #[test]
    fn openai_monthly_usage_renders_only_the_reported_window() {
        let info = UsageInfo {
            provider: UsageProvider::OpenAI,
            primary_limit_label: Some("Monthly".to_string()),
            five_hour: 1.0,
            available: true,
            ..Default::default()
        };

        let lines = render_usage_compact(&info, 40, false, None);
        let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");

        assert!(text.contains("Monthly"));
        assert!(!text.contains("5-hour"));
        assert!(!text.contains("Weekly"));
        assert_eq!(lines.len(), 2); // Provider label plus one quota bar.
    }

    #[test]
    fn usage_widget_shows_masked_account_and_drops_it_when_narrow() {
        let info = UsageInfo {
            provider: UsageProvider::OpenAI,
            primary_limit_label: Some("7-day".to_string()),
            five_hour: 0.4,
            available: true,
            account_hint: Some("j***5@gmail.com".to_string()),
            ..Default::default()
        };

        let wide = render_usage_compact(&info, 48, false, None);
        assert_eq!(line_text(&wide[0]), "OpenAI limits · j***5@gmail.com");
        let narrow = render_usage_compact(&info, 20, false, None);
        assert_eq!(line_text(&narrow[0]), "OpenAI limits");

        let data = InfoWidgetData {
            usage_info: Some(info.clone()),
            ..Default::default()
        };
        let framed = render_usage_widget(&data, Rect::new(0, 0, 40, 3));
        let all = framed.all_lines().iter().map(line_text).collect::<Vec<_>>();
        assert!(all.iter().any(|line| line == "j***5@gmail.com"));

        let exhausted = InfoWidgetData {
            usage_info: Some(UsageInfo {
                limit_reached: true,
                ..info
            }),
            ..Default::default()
        };
        let framed = render_usage_widget(&exhausted, Rect::new(0, 0, 40, 3));
        let all = framed.all_lines().iter().map(line_text).collect::<Vec<_>>();
        assert!(all.iter().any(|line| line == "j***5@gmail.com"));
    }

    #[test]
    fn usage_widget_account_hint_survives_the_real_narrow_widget_width() {
        let data = InfoWidgetData {
            usage_info: Some(UsageInfo {
                provider: UsageProvider::Anthropic,
                primary_limit_label: Some("5-hour".to_string()),
                five_hour: 0.4,
                available: true,
                account_hint: Some("j***5@gmail.com".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        // Live layout places the usage widget at 29 columns.
        let framed = render_usage_widget(&data, Rect::new(0, 0, 27, 2));
        let backend = ratatui::backend::TestBackend::new(29, 4);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let block = framed.apply(ratatui::widgets::Block::bordered(), 29);
                f.render_widget(block, Rect::new(0, 0, 29, 4));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..4)
            .map(|y| (0..29).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        assert!(rows[0].contains("Anthropic limits"), "{rows:?}");
        assert!(rows[3].contains("j***5@gmail.com"), "{rows:?}");
        assert!(rows[3].ends_with("j***5@gmail.com ┘"), "{rows:?}");
    }
}

fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        format!("{}", tokens)
    }
}
