//! First-run onboarding welcome screen.
//!
//! Rendered in place of the normal empty-state transcript when
//! `TuiState::onboarding_welcome_active()` is true (brand-new install /
//! unauthenticated / new user, or `/onboarding-preview`).
//!
//! Layout, top to bottom, vertically centered in the chat area:
//!   1. "Welcome to jcode onboarding" title.
//!   2. The login / getting-started prompt.

use super::dim_color;
use crate::tui::TuiState;
use crate::tui::color_support::rgb;
use ratatui::{prelude::*, widgets::Paragraph};

const GAP: u16 = 1;

/// Accent color for the welcome title.
fn welcome_accent() -> Color {
    rgb(138, 180, 248)
}

/// Append the universal "Esc to skip" hint shown on every guided onboarding
/// phase. This advertises the escape hatch that guarantees the user can always
/// leave onboarding (see `handle_onboarding_continue_prompt_key`), so a first-
/// run user is never visibly trapped. Kept dim and on its own line so it never
/// competes with the primary action.
fn push_esc_skip_hint(lines: &mut Vec<Line<'static>>, align: Alignment) {
    lines.push(Line::from(""));
    lines.push(
        Line::from(Span::styled(
            "Esc to skip onboarding (log in later with /login).",
            Style::default().fg(dim_color()),
        ))
        .alignment(align),
    );
}

/// Whether the terminal renders the U+25D6/U+25D7 half-circle pill caps as
/// clean full-cell semicircles. Kitty does; ghostty, Apple Terminal, and the
/// VS Code terminal draw them as small floating glyphs that break the capsule
/// illusion, so those fall back to half-block caps that render solidly
/// everywhere. Override with `JCODE_ROUNDED_PILLS=on|off`.
fn rounded_pill_caps_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        // Golden/eval tests assert the canonical rounded glyphs; keep test
        // renders deterministic regardless of the terminal running the tests.
        if cfg!(test) {
            return true;
        }
        if let Ok(raw) = jcode_env::var("JCODE_ROUNDED_PILLS") {
            match raw.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => return true,
                "0" | "false" | "no" | "off" => return false,
                _ => {}
            }
        }
        if let Ok(tp) = jcode_env::var("TERM_PROGRAM") {
            let tp = tp.to_ascii_lowercase();
            if tp == "ghostty" || tp == "apple_terminal" || tp == "vscode" {
                return false;
            }
        }
        if jcode_env::var("GHOSTTY_RESOURCES_DIR").is_ok()
            || jcode_env::var("GHOSTTY_BIN_DIR").is_ok()
        {
            return false;
        }
        if let Ok(term) = jcode_env::var("TERM")
            && term.to_ascii_lowercase().contains("ghostty")
        {
            return false;
        }
        true
    })
}

/// Build one rounded "lozenge" pill: half-circle end caps (`◖` / `◗`) around a
/// padded label. Both states are solid capsules; the selected pill has a bright
/// accent fill + BOLD label, the unselected one a muted dark-gray fill with no
/// bold. The BOLD-vs-not-bold contrast is a non-color attribute, so the
/// selection survives on monochrome terminals (Tier 10 color-independence).
fn lozenge_pill_spans(label: &str, filled: bool) -> Vec<Span<'static>> {
    // Both states are solid capsules (the ◖/◗ caps are filled half-circles, so a
    // "hollow" outline reads as stray half-moons). The selected pill uses the
    // bright accent fill + BOLD label; the unselected one a muted dark-gray fill
    // with no bold. The BOLD-vs-not contrast is a non-color attribute, so the
    // selection survives on monochrome terminals (Tier 10 color-independence).
    let (fill, text_fg, bold) = if filled {
        (welcome_accent(), rgb(20, 24, 32), true)
    } else {
        (rgb(58, 62, 70), rgb(170, 174, 182), false)
    };

    let cap = Style::default().fg(fill);
    let mut body = Style::default().fg(text_fg).bg(fill);
    if bold {
        body = body.add_modifier(Modifier::BOLD);
    }
    // Half-circle caps where they render well; half-block caps (`▐` / `▌`)
    // elsewhere. Half blocks are part of the universally-supported block
    // elements range, so the capsule stays a solid, aligned shape in every
    // terminal font (the corners are square, but nothing floats or clips).
    let (left_cap, right_cap) = if rounded_pill_caps_supported() {
        ("\u{25D6}", "\u{25D7}")
    } else {
        ("\u{2590}", "\u{258C}")
    };
    vec![
        Span::styled(left_cap, cap),
        Span::styled(format!(" {label} "), body),
        Span::styled(right_cap, cap),
    ]
}

/// Build the Yes/No selector as a pair of rounded lozenge pills. The selected
/// option is a bright filled pill; the other is a muted dark capsule. The shape
/// and fill carry the selection visually so no instruction sentence is needed.
fn yes_no_pill_line(yes_highlighted: bool, align: Alignment) -> Line<'static> {
    let mut spans = Vec::new();
    spans.extend(lozenge_pill_spans("Yes", yes_highlighted));
    spans.push(Span::raw("   "));
    spans.extend(lozenge_pill_spans("No", !yes_highlighted));
    Line::from(spans).alignment(align)
}

/// Build the 4-option first-run login choice pills (OpenAI, Claude, API key,
/// Skip). Fits on a single row at 46+ columns and gracefully stacks into two
/// balanced rows on narrower terminals so pills never clip or wrap mid-cap.
fn login_choice_pill_lines(
    selected: crate::tui::OnboardingLoginChoice,
    width: u16,
    align: Alignment,
) -> Vec<Line<'static>> {
    use crate::tui::OnboardingLoginChoice as Choice;
    if width >= 46 {
        let mut spans = Vec::new();
        for (i, option) in Choice::ALL.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            spans.extend(lozenge_pill_spans(option.label(), option == selected));
        }
        vec![Line::from(spans).alignment(align)]
    } else {
        let mut top = Vec::new();
        top.extend(lozenge_pill_spans(
            Choice::OpenAi.label(),
            selected == Choice::OpenAi,
        ));
        top.push(Span::raw("  "));
        top.extend(lozenge_pill_spans(
            Choice::Claude.label(),
            selected == Choice::Claude,
        ));
        let mut bottom = Vec::new();
        bottom.extend(lozenge_pill_spans(
            Choice::ApiKey.label(),
            selected == Choice::ApiKey,
        ));
        bottom.push(Span::raw("  "));
        bottom.extend(lozenge_pill_spans(
            Choice::Skip.label(),
            selected == Choice::Skip,
        ));
        vec![
            Line::from(top).alignment(align),
            Line::from(bottom).alignment(align),
        ]
    }
}

/// A rounded "Continue" pill button. Rendered above the import list so the user
/// can reach the commit action just by arrowing up out of the rows (no need to
/// read a "Press Enter" instruction). Uses the same lozenge style as the Yes/No
/// pills: a filled accent capsule when `focused`, a hollow outline otherwise.
fn continue_pill_line(focused: bool, align: Alignment) -> Line<'static> {
    Line::from(lozenge_pill_spans("Continue", focused)).alignment(align)
}

/// The summary-screen action row. A new user can import the logins we found,
/// with secondary controls for a selective import and telemetry settings.
fn import_summary_pills_line(
    focused: crate::tui::ImportSummaryPill,
    align: Alignment,
) -> Line<'static> {
    use crate::tui::ImportSummaryPill as Pill;
    let mut spans = Vec::new();
    spans.extend(lozenge_pill_spans("Continue", focused == Pill::Continue));
    spans.push(Span::raw("   "));
    spans.extend(lozenge_pill_spans(
        "Import less",
        focused == Pill::ImportLess,
    ));
    spans.push(Span::raw("   "));
    spans.extend(lozenge_pill_spans(
        "Telemetry settings",
        focused == Pill::Telemetry,
    ));
    Line::from(spans).alignment(align)
}

/// The telemetry settings sub-page: a preselected "Continue" pill on top, then
/// one checkbox per telemetry category with a dim caption. Reached from the
/// "Telemetry settings" pill on the import summary; Esc returns unchanged.
fn telemetry_settings_lines(
    page: crate::tui::TelemetryPage,
    env_forced_off: bool,
    align: Alignment,
) -> Vec<Line<'static>> {
    use crate::telemetry::TelemetryCategory;
    let dim = Style::default().fg(dim_color());
    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            "Telemetry settings",
            Style::default()
                .fg(welcome_accent())
                .add_modifier(Modifier::BOLD),
        ))
        .alignment(align),
        Line::from(""),
        Line::from(lozenge_pill_spans("Continue", page.cursor == 0)).alignment(align),
        Line::from(""),
    ];

    // Same Yes/No two-column layout as the "Import less" page: a header row,
    // then one row per category with a filled dot under the chosen column and
    // a dim caption beneath. Every row is padded to one block width so the
    // centered block stays left-aligned internally.
    use unicode_width::UnicodeWidthStr;
    const COL_W: usize = 5;
    const GAP: &str = "  ";
    let center_cell = |s: &str| {
        let total = COL_W.saturating_sub(s.width());
        let left = total / 2;
        format!("{}{}{}", " ".repeat(left), s, " ".repeat(total - left))
    };
    let left_width = TelemetryCategory::ALL
        .iter()
        .map(|c| c.label().width())
        .max()
        .unwrap_or(0);
    // Layout: "> " gutter, Yes column, gap, No column, gap, label.
    let row_width = 2 + COL_W * 2 + GAP.len() * 2 + left_width;
    let block_width = row_width;
    let pad = |used: usize| " ".repeat(block_width.saturating_sub(used));

    let filled = Style::default()
        .fg(rgb(126, 211, 159))
        .add_modifier(Modifier::BOLD);
    let empty = dim;
    let header_style = dim.add_modifier(Modifier::BOLD);
    lines.push(
        Line::from(vec![
            Span::raw("  "),
            Span::styled(center_cell("Yes"), header_style),
            Span::raw(GAP),
            Span::styled(center_cell("No"), header_style),
            Span::raw(pad(2 + COL_W * 2 + GAP.len())),
        ])
        .alignment(align),
    );
    for (i, category) in TelemetryCategory::ALL.into_iter().enumerate() {
        let focused = page.cursor == i + 1;
        let checked = page.checked[i];
        let label_style = if checked {
            Style::default().fg(rgb(210, 210, 210))
        } else {
            dim
        };
        let (yes_glyph, yes_style, no_glyph, no_style) = if checked {
            ("●", filled, "○", empty)
        } else {
            ("○", empty, "●", filled)
        };
        lines.push(
            Line::from(vec![
                Span::styled(
                    if focused { "> " } else { "  " },
                    Style::default().fg(welcome_accent()),
                ),
                Span::styled(center_cell(yes_glyph), yes_style),
                Span::raw(GAP),
                Span::styled(center_cell(no_glyph), no_style),
                Span::raw(GAP),
                Span::styled(category.label(), label_style),
                Span::raw(pad(2
                    + COL_W * 2
                    + GAP.len() * 2
                    + category.label().width())),
            ])
            .alignment(align),
        );
    }
    // Describe only the focused category, in one dim line under the list, so
    // the rows stay compact. Always reserve the line so nothing jumps.
    lines.push(Line::from(""));
    let description = page
        .cursor
        .checked_sub(1)
        .and_then(|i| TelemetryCategory::ALL.get(i))
        .map(|c| c.caption())
        .unwrap_or("");
    lines.push(Line::from(Span::styled(description, dim)).alignment(align));
    lines.push(Line::from(""));

    if env_forced_off {
        lines.push(
            Line::from(Span::styled(
                "Your environment already disables telemetry (JCODE_NO_TELEMETRY).",
                dim,
            ))
            .alignment(align),
        );
    }
    lines.push(
        Line::from(Span::styled(
            "Left/Right pick Yes/No. Esc goes back. Change later with /telemetry.",
            dim,
        ))
        .alignment(align),
    );
    lines
}

/// Render the read-only detected-login list for the import summary screen: one
/// dim checkmarked row per detected login. No cursor, no columns - the user is
/// just being shown what we found before they hit Continue.
fn import_summary_lines(prompt: &crate::tui::LoginImportPrompt) -> Vec<Line<'static>> {
    let check_style = Style::default()
        .fg(rgb(126, 211, 159))
        .add_modifier(Modifier::BOLD);
    // Pad every row to the widest so the centered block is left-aligned.
    use unicode_width::UnicodeWidthStr;
    let row_width = |row: &crate::tui::LoginImportRow| {
        2 + row.provider_summary.width() + 3 + row.source_name.width()
    };
    let block_width = prompt.rows.iter().map(row_width).max().unwrap_or(0);
    prompt
        .rows
        .iter()
        .map(|row| {
            Line::from(vec![
                Span::styled("✓ ", check_style),
                Span::styled(
                    row.provider_summary.clone(),
                    Style::default().fg(rgb(210, 210, 210)),
                ),
                Span::styled(
                    format!(" ({})", row.source_name),
                    Style::default().fg(dim_color()),
                ),
                Span::raw(" ".repeat(block_width - row_width(row))),
            ])
            .alignment(Alignment::Center)
        })
        .collect()
}

/// Render the import screen body: a "Yes / No" header row, then one row per
/// detected login. Each login has a circle under the Yes column and a circle
/// under the No column; the *filled* circle is the current choice. Every login
/// defaults to "Yes" (import), so the pre-selected state is obvious: the Yes
/// column is already filled. The cursor row is marked with a `>` gutter, and
/// Left/Right move the choice between Yes and No.
///
/// The header, circles, and gutter are interactive-widget glyphs, not
/// load-bearing prose: the surrounding ASCII copy ("We found N existing
/// logins", "Imports all checked in Ns") already conveys state in plain text.
fn import_two_column_lines(prompt: &crate::tui::LoginImportPrompt) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();

    // Left column width: the widest "<cursor>Provider (source)" entry, so the
    // Yes/No circle columns line up cleanly. The 2-cell cursor gutter is
    // included so the columns do not shift when the cursor moves.
    let left_width = prompt
        .rows
        .iter()
        .map(|r| 2 + r.provider_summary.chars().count() + 2 + r.source_name.chars().count() + 1)
        .max()
        .unwrap_or(0)
        .max(12);

    // Fixed-width Yes/No columns so the header labels sit directly above the
    // circles. Each column is `COL_W` cells with the glyph centered; a small gap
    // separates the two columns.
    const COL_W: usize = 5;
    const GAP: &str = "  ";
    let center_cell = |s: &str| {
        let len = s.chars().count();
        let total = COL_W.saturating_sub(len);
        let left = total / 2;
        let right = total - left;
        format!("{}{}{}", " ".repeat(left), s, " ".repeat(right))
    };

    let yes_color = rgb(126, 211, 159);
    let filled = Style::default().fg(yes_color).add_modifier(Modifier::BOLD);
    let empty = Style::default().fg(dim_color());
    let header_style = Style::default()
        .fg(dim_color())
        .add_modifier(Modifier::BOLD);

    // Header row: blank under the provider column, then "Yes" and "No" labels
    // centered over their circle columns.
    out.push(
        Line::from(vec![
            Span::raw(" ".repeat(left_width)),
            Span::styled(center_cell("Yes"), header_style),
            Span::raw(GAP),
            Span::styled(center_cell("No"), header_style),
        ])
        .alignment(Alignment::Center),
    );

    for (i, row) in prompt.rows.iter().enumerate() {
        // While the Continue pill is focused, no login row shows the `>` gutter.
        let is_cursor = !prompt.continue_focused && i == prompt.cursor;
        // A `> ` gutter marks the row the arrow keys act on.
        let cursor_marker = if is_cursor { "> " } else { "  " };
        let cursor_style = Style::default().fg(welcome_accent());
        let label_style = if row.checked {
            Style::default().fg(rgb(210, 210, 210))
        } else {
            Style::default().fg(dim_color())
        };

        // Compose the left cell, then pad it out to left_width so the circle
        // columns align regardless of provider/source length.
        let left_text = format!(
            "{}{} ({})",
            cursor_marker, row.provider_summary, row.source_name
        );
        let pad = left_width.saturating_sub(left_text.chars().count());

        // Filled circle marks the chosen column; the other is a hollow outline.
        let (yes_glyph, yes_style, no_glyph, no_style) = if row.checked {
            ("●", filled, "○", empty)
        } else {
            ("○", empty, "●", filled)
        };

        let spans: Vec<Span<'static>> = vec![
            Span::styled(cursor_marker, cursor_style),
            Span::styled(row.provider_summary.clone(), label_style),
            Span::styled(
                format!(" ({})", row.source_name),
                Style::default().fg(dim_color()),
            ),
            Span::raw(" ".repeat(pad)),
            Span::styled(center_cell(yes_glyph), yes_style),
            Span::raw(GAP),
            Span::styled(center_cell(no_glyph), no_style),
        ];
        out.push(Line::from(spans).alignment(Alignment::Center));
    }

    out
}

/// Welcome title line, rendered above the phase body.
fn welcome_title_line() -> Line<'static> {
    Line::from(Span::styled(
        "Welcome to jcode onboarding",
        Style::default()
            .fg(welcome_accent())
            .add_modifier(Modifier::BOLD),
    ))
    .alignment(Alignment::Center)
}

/// Short keyboard hint rendered on guided phases. Replaces
/// the old multi-line instruction prose: the interactive pills/rows already show
/// what is selectable, so a one-liner is enough.
fn keyboard_hint_line() -> Line<'static> {
    Line::from(Span::styled(
        "Use your keyboard to navigate.",
        Style::default().fg(dim_color()),
    ))
    .alignment(Alignment::Center)
}

/// The phase-specific body of the welcome screen (everything below the title and
/// keyboard hint), so this no longer emits the title itself.
fn welcome_body_lines(app: &dyn TuiState, width: u16) -> Vec<Line<'static>> {
    let align = Alignment::Center;
    let mut lines: Vec<Line<'static>> = Vec::new();

    use crate::tui::OnboardingWelcomeKind;
    match app.onboarding_welcome_kind() {
        OnboardingWelcomeKind::Login {
            import,
            importing,
            error,
            repair_agent_label,
        } => {
            match import {
                None if importing => {
                    // The user committed the import; it's running. Show progress
                    // instead of the manual-login recovery copy so we never tell
                    // the user to "log in again" right after they chose to import.
                    lines.push(
                        Line::from(Span::styled(
                            "Importing your logins…",
                            Style::default()
                                .fg(welcome_accent())
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    lines.push(
                        Line::from(Span::styled(
                            "Hang tight, this only takes a moment.",
                            Style::default().fg(dim_color()),
                        ))
                        .alignment(align),
                    );
                }
                None if error.is_some() => {
                    // A prior import failed. Explain what happened and give a
                    // concrete, guaranteed next step (Enter opens the picker).
                    let reason = error.unwrap_or_default();
                    lines.push(
                        Line::from(Span::styled(
                            "We couldn't import those logins.",
                            Style::default()
                                .fg(rgb(240, 180, 120))
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    if !reason.is_empty() {
                        lines.push(
                            Line::from(Span::styled(reason, Style::default().fg(dim_color())))
                                .alignment(align),
                        );
                    }
                    lines.push(Line::from(""));
                    lines.push(
                        Line::from(Span::styled(
                            "No problem - you can log in directly.",
                            Style::default()
                                .fg(welcome_accent())
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    lines.push(
                        Line::from(Span::styled(
                            "Press Enter to choose a provider (OpenAI, Anthropic, and more).",
                            Style::default().fg(dim_color()),
                        ))
                        .alignment(align),
                    );
                    // If we detected a coding agent the user recently used, offer
                    // to hand the fix to it (it can run jcode's auth-test and add
                    // the key non-interactively).
                    if let Some(agent) = repair_agent_label {
                        lines.push(
                            Line::from(Span::styled(
                                format!("Press H to have {agent} help fix this for you."),
                                Style::default().fg(welcome_accent()),
                            ))
                            .alignment(align),
                        );
                    }
                }
                None => {
                    lines.push(
                        Line::from(Span::styled(
                            "First, log in to get started.",
                            Style::default()
                                .fg(welcome_accent())
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    lines.push(
                        Line::from(Span::styled(
                            "Press Enter to pick who to log in with (OpenAI, Anthropic, and more).",
                            Style::default().fg(dim_color()),
                        ))
                        .alignment(align),
                    );
                }
                Some(prompt) if !prompt.choosing => {
                    // Telemetry settings sub-page takes over the body while
                    // it is open, then returns to the summary below.
                    if let Some(page) = prompt.telemetry {
                        lines.extend(telemetry_settings_lines(
                            page,
                            prompt.telemetry_env_forced_off,
                            align,
                        ));
                        return lines;
                    }
                    // Summary screen (default): show what we detected as a
                    // read-only checkmarked list, then land the user on a
                    // preselected "Continue" pill that imports everything.
                    // "Import less" opens the per-login list; "Telemetry
                    // settings" opens the telemetry sub-page.
                    let found = prompt.rows.len();
                    lines.push(
                        Line::from(Span::styled(
                            format!(
                                "Choose how to get started. We found {found} existing login{}:",
                                if found == 1 { "" } else { "s" }
                            ),
                            Style::default()
                                .fg(welcome_accent())
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    lines.push(Line::from(""));
                    lines.extend(import_summary_lines(&prompt));
                    lines.push(Line::from(""));
                    lines.push(import_summary_pills_line(prompt.summary_pill, align));
                }
                Some(prompt) => {
                    // Choose mode: a short "Import:" label, the Continue pill,
                    // then the per-login rows. The interactive pill + rows show
                    // what is selectable, so we drop the old instruction prose
                    // and countdown sentence to keep the screen uncluttered.
                    lines.push(
                        Line::from(Span::styled(
                            "Import:",
                            Style::default()
                                .fg(welcome_accent())
                                .add_modifier(Modifier::BOLD),
                        ))
                        .alignment(align),
                    );
                    lines.push(Line::from(""));

                    // Continue pill: arrowing up out of the first row (or down
                    // past the last) focuses it; Enter commits the import.
                    lines.push(continue_pill_line(prompt.continue_focused, align));
                    lines.push(Line::from(""));

                    // Per-login rows: each provider has a Yes/No choice, "Yes"
                    // (import) lit by default. Up/down move, Left/Right flip.
                    lines.extend(import_two_column_lines(&prompt));
                }
            }
            push_esc_skip_hint(&mut lines, align);
            return lines;
        }
        OnboardingWelcomeKind::LoginOpenAi { choice } => {
            lines.push(
                Line::from(Span::styled(
                    "How would you like to log in?",
                    Style::default()
                        .fg(welcome_accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .alignment(align),
            );
            lines.push(Line::from(""));

            // Rounded lozenge pills for the 4 primary choices; selection is
            // carried by fill + BOLD so monochrome terminals stay legible.
            lines.extend(login_choice_pill_lines(choice, width, align));
            push_esc_skip_hint(&mut lines, align);
            return lines;
        }
        OnboardingWelcomeKind::ContinuePrompt {
            cli_label,
            yes_highlighted,
            seconds_left,
        } => {
            lines.push(Line::from(""));
            lines.push(
                Line::from(Span::styled(
                    format!("Continue where you left off in {cli_label}?"),
                    Style::default()
                        .fg(welcome_accent())
                        .add_modifier(Modifier::BOLD),
                ))
                .alignment(align),
            );
            lines.push(Line::from(""));

            // Rounded Yes/No pills; selection shown visually so the hint stays
            // short. The countdown line below already explains the default.
            lines.push(yes_no_pill_line(yes_highlighted, align));
            lines.push(Line::from(""));
            lines.push(
                Line::from(Span::styled(
                    format!("Opens the resume menu automatically in {seconds_left}s…"),
                    Style::default().fg(dim_color()),
                ))
                .alignment(align),
            );
            push_esc_skip_hint(&mut lines, align);
            return lines;
        }
        OnboardingWelcomeKind::Serverless(view) => {
            lines.extend(serverless_page_lines(&view, align));
            return lines;
        }
        OnboardingWelcomeKind::Suggestions => {}
    }

    let suggestions = app.suggestion_prompts();
    if !suggestions.is_empty() {
        lines.push(Line::from(""));
        for (i, (label, prompt)) in suggestions.iter().enumerate() {
            let is_login = prompt.starts_with('/');
            let spans = if is_login {
                vec![
                    Span::styled(
                        format!("{} ", label),
                        Style::default()
                            .fg(welcome_accent())
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("(type {})", prompt),
                        Style::default().fg(dim_color()),
                    ),
                ]
            } else {
                vec![
                    Span::styled(
                        format!("[{}] ", i + 1),
                        Style::default().fg(welcome_accent()),
                    ),
                    Span::styled(label.clone(), Style::default().fg(rgb(200, 200, 200))),
                ]
            };
            lines.push(Line::from(spans).alignment(align));
        }
        if suggestions.len() > 1 {
            lines.push(Line::from(""));
            lines.push(
                Line::from(Span::styled(
                    format!("Press 1-{} or type anything to start", suggestions.len()),
                    Style::default().fg(dim_color()),
                ))
                .alignment(align),
            );
        }
    }

    lines
}

/// Draw the full onboarding welcome screen into `area`.
///
/// Vertical structure (top to bottom):
///   title, keyboard hint, gap, phase body.
///
/// Telemetry is not explained up front: the "Telemetry settings" pill on the
/// import summary owns that, which keeps the first page clean.
pub(super) fn draw_onboarding_welcome(frame: &mut Frame, app: &dyn TuiState, area: Rect) {
    if area.width < 4 || area.height < 6 {
        // Too small for the full treatment: fall back to a minimal welcome.
        let mut lines = vec![welcome_title_line()];
        lines.extend(welcome_body_lines(app, area.width));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    }

    let body = welcome_body_lines(app, area.width);
    let body_h = body.len() as u16;
    const TITLE_H: u16 = 1;
    const HINT_H: u16 = 1;

    // The title/hint block is dropped first when the area is short so the
    // phase body (the actionable part) always fits.
    let show_title_block = area.height > TITLE_H + HINT_H + body_h + GAP;

    let used = if show_title_block {
        TITLE_H + HINT_H + GAP + body_h
    } else {
        body_h
    };
    let pad_top = area.height.saturating_sub(used) / 2;

    let mut constraints = vec![Constraint::Length(pad_top)];
    if show_title_block {
        constraints.push(Constraint::Length(TITLE_H));
        constraints.push(Constraint::Length(HINT_H));
        constraints.push(Constraint::Length(GAP));
    }
    constraints.push(Constraint::Length(body_h));
    constraints.push(Constraint::Min(0));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);

    // chunks[0] = top pad, then optional title/hint/gap, then body.
    let mut idx = 1;
    if show_title_block {
        frame.render_widget(
            Paragraph::new(welcome_title_line()).alignment(Alignment::Center),
            chunks[idx],
        );
        frame.render_widget(
            Paragraph::new(keyboard_hint_line()).alignment(Alignment::Center),
            chunks[idx + 1],
        );
        idx += 3; // title, hint, gap
    }
    frame.render_widget(
        Paragraph::new(body).alignment(Alignment::Center),
        chunks[idx],
    );
}

/// The serverless runtime page: what it is, the free hours, and how to create
/// the Jcode account (detected email, another email, Google, or skip).
fn serverless_page_lines(
    view: &crate::tui::ServerlessView,
    align: Alignment,
) -> Vec<Line<'static>> {
    use crate::tui::ServerlessViewStep as Step;
    let accent = Style::default()
        .fg(welcome_accent())
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(dim_color());
    let text = |s: String, style: Style| Line::from(Span::styled(s, style)).alignment(align);
    let mut lines = vec![
        Line::from(""),
        text("Serverless Jcode runtime".into(), accent),
        text(
            "Sessions keep running in the cloud, even when your laptop sleeps.".into(),
            dim,
        ),
        text("Tools still run on this computer by default.".into(), dim),
        Line::from(""),
        text(
            format!(
                "Free: {} serverless session hours per user per month.",
                view.free_hours
            ),
            Style::default().fg(rgb(120, 200, 140)),
        ),
        text("Local sessions remain unrestricted.".into(), dim),
        Line::from(""),
    ];
    match &view.step {
        Step::Choose => {
            lines.push(text("Create your free account with:".into(), accent));
            lines.push(Line::from(""));
            // Lay the options out as one aligned column: pills share a width
            // and captions are padded to a shared width, so every centered
            // row starts at the same column. Long captions are truncated.
            use unicode_width::UnicodeWidthStr;
            const MAX_CAPTION: usize = 36;
            let captions: Vec<String> = view
                .options
                .iter()
                .map(|(_, c, _)| truncate_cells(c, MAX_CAPTION))
                .collect();
            let label_w = view
                .options
                .iter()
                .map(|(l, _, _)| l.width())
                .max()
                .unwrap_or(0);
            let caption_w = captions.iter().map(|c| c.width()).max().unwrap_or(0);
            for (i, (label, _, is_skip)) in view.options.iter().enumerate() {
                let focused = i == view.cursor;
                let caption = &captions[i];
                let padded = format!("{label}{}", " ".repeat(label_w - label.width()));
                let mut spans = lozenge_pill_spans(&padded, focused);
                if caption_w > 0 {
                    spans.push(Span::styled(
                        format!("  {caption}{}", " ".repeat(caption_w - caption.width())),
                        dim,
                    ));
                }
                if *is_skip && i > 0 {
                    lines.push(Line::from(""));
                }
                lines.push(Line::from(spans).alignment(align));
            }
        }
        Step::EnterEmail => {
            lines.push(text("Your email:".into(), accent));
            lines.push(text(format!("{}▏", view.input), Style::default()));
            lines.push(Line::from(""));
            lines.push(text(
                "Enter to send a sign-in code · Esc to go back".into(),
                dim,
            ));
        }
        Step::EnterCode { email } => {
            lines.push(text(format!("We sent a 6-digit code to {email}"), accent));
            let mut code: String = view.input.clone();
            while code.chars().count() < 6 {
                code.push('_');
            }
            let spaced: String = code
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            lines.push(text(spaced, Style::default().add_modifier(Modifier::BOLD)));
            lines.push(Line::from(""));
            lines.push(text("Type the code · Esc to go back".into(), dim));
        }
        Step::Browser => {
            lines.push(text("Continue with Google in your browser…".into(), accent));
            lines.push(text("Esc to go back".into(), dim));
        }
    }
    if view.busy {
        lines.push(text("Working…".into(), dim));
    }
    if let Some(error) = &view.error {
        lines.push(Line::from(""));
        lines.push(text(error.clone(), Style::default().fg(rgb(230, 120, 120))));
    }
    if matches!(view.step, Step::Choose) {
        lines.push(Line::from(""));
        lines.push(text(
            "Enter to choose · Esc to skip (not recommended)".into(),
            dim,
        ));
    }
    lines
}

/// Truncate to `max` display cells, ending with an ellipsis when cut.
fn truncate_cells(s: &str, max: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if s.width() <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw + 1 > max {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod serverless_allowance_tests {
    use super::*;

    #[test]
    fn serverless_onboarding_scopes_monthly_allowance_to_serverless_sessions() {
        let view = crate::tui::ServerlessView {
            step: crate::tui::ServerlessViewStep::Choose,
            options: Vec::new(),
            cursor: 0,
            input: String::new(),
            busy: false,
            error: None,
            free_hours: 50,
        };
        let rendered = serverless_page_lines(&view, Alignment::Left)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("50 serverless session hours per user per month"));
        assert!(rendered.contains("Local sessions remain unrestricted."));
        assert!(!rendered.to_lowercase().contains("token"));
    }
}
