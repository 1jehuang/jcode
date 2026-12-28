//! Read-only dashboard chrome. Report the last client frame and the cumulative
//! header flag separately. Neither describes what was visible at a given turn.
use super::{accent_color, dim_color, truncate_line_with_ellipsis_to_width};
use crate::serverless::gateway::client_view::Header;
use crate::tui::ReplayFacts;
use ratatui::prelude::*;

pub(super) fn banner(facts: &ReplayFacts, width: u16) -> Vec<Line<'static>> {
    let tag = if facts.background {
        "Background · reconstructed"
    } else if facts.startup.is_some() && width >= 46 {
        "Read-only replay · Home: header · End: latest"
    } else {
        "Read-only replay"
    };
    let (header, client) = if let Some(view) = &facts.client_view {
        let frame = view.frame;
        let visibility = match frame.header {
            Header::Visible => "visible",
            Header::ScrolledOff => "scrolled off",
            Header::Hidden => "hidden",
        };
        let seen = if view.header_seen { "yes" } else { "no" };
        let layout = if frame.centered {
            "centered"
        } else {
            "left-aligned"
        };
        (
            format!("Header: {visibility} · ever seen: {seen}"),
            format!(
                "Client: {} · {}×{} · {layout}",
                frame.surface.label(),
                frame.cols,
                frame.rows
            ),
        )
    } else {
        (
            "Header: unknown · ever seen: unknown".to_owned(),
            "Client view unavailable".to_owned(),
        )
    };

    // Fit complete groups on one row when possible. On narrower terminals keep
    // each group intact on its own row, ellipsizing only if it cannot fit alone.
    let budget = usize::from(width);
    let mut rows = Vec::new();
    let mut row = Line::from(Span::styled(
        tag,
        Style::default().fg(accent_color()).bold(),
    ));
    for field in [header, client] {
        let span = Span::raw(field);
        let separator = Span::styled(" · ", Style::default().fg(dim_color()));
        if row.width() + separator.width() + span.width() <= budget {
            row.spans.extend([separator, span]);
        } else {
            rows.push(truncate_line_with_ellipsis_to_width(&row, budget));
            row = Line::from(span);
        }
    }
    rows.push(truncate_line_with_ellipsis_to_width(&row, budget));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serverless::gateway::client_view::{ClientView, Frame, Surface};

    #[test]
    fn replay_banner_separates_current_header_from_cumulative_seen_and_fits_cells() {
        for (header, seen, expected) in [
            (Header::Visible, true, "Header: visible · ever seen: yes"),
            (
                Header::ScrolledOff,
                true,
                "Header: scrolled off · ever seen: yes",
            ),
            (Header::Hidden, true, "Header: hidden · ever seen: yes"),
            (Header::Hidden, false, "Header: hidden · ever seen: no"),
        ] {
            let facts = ReplayFacts {
                snapshot: true,
                background: true,
                client_view: Some(ClientView {
                    frame: Frame {
                        cols: 128,
                        rows: 37,
                        centered: false,
                        header,
                        surface: Surface::ModelPicker,
                    },
                    header_seen: seen,
                    ..Default::default()
                }),
                ..Default::default()
            };
            for width in 0..=128 {
                let rows = banner(&facts, width);
                assert!(rows.len() <= 3);
                assert!(rows.iter().all(|row| row.width() <= usize::from(width)));
                let text = rows
                    .iter()
                    .map(Line::to_string)
                    .collect::<Vec<_>>()
                    .join("\n");
                if width >= 48 {
                    assert!(text.contains("Background · reconstructed"), "{text}");
                    assert!(text.contains(expected), "{text}");
                    assert!(
                        text.contains("Client: model picker · 128×37 · left-aligned"),
                        "{text}"
                    );
                } else if (1..26).contains(&width) {
                    assert!(text.contains('…'), "{text}");
                }
                if width == 128 {
                    assert_eq!(rows.len(), 1);
                }
            }
        }
    }

    #[test]
    fn legacy_and_unsupported_reports_are_unknown_not_hidden() {
        for file in [
            serde_json::json!({"snapshot": true}),
            serde_json::json!({"snapshot": true, "client_view": null}),
            serde_json::json!({"snapshot": true, "client_view": {"new_schema": true}}),
            serde_json::json!({"snapshot": true, "client_view": ClientView::default()}),
        ] {
            let facts: ReplayFacts = serde_json::from_value(file).unwrap();
            assert!(facts.snapshot && facts.client_view.is_none());
            let text = banner(&facts, 100)[0].to_string();
            assert!(text.contains("Read-only replay"));
            assert!(text.contains("Header: unknown · ever seen: unknown"));
            assert!(text.contains("Client view unavailable"));
            assert!(!text.contains("hidden") && !text.contains("Background"));
        }
    }
}
