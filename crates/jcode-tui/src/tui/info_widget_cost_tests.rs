use super::super::{AuthMethod, compute_page_layout, render_sections};
use super::*;

#[test]
fn cost_based_usage_widgets_show_tokens_but_price_only_in_overscroll() {
    let usage = UsageInfo {
        provider: UsageProvider::CostBased,
        total_cost: 0.01234,
        input_tokens: 12_345,
        output_tokens: 678,
        available: true,
        ..Default::default()
    };
    let data = InfoWidgetData {
        usage_info: Some(usage.clone()),
        ..Default::default()
    };

    assert!(data.has_data_for(WidgetKind::UsageLimits));

    let expanded_text = lines_text(&render_usage_widget(&data, Rect::new(0, 0, 40, 4)).all_lines());
    // Cost-based providers carry the dollar total on the top border and the
    // compact row; the body keeps the token counts.
    assert!(expanded_text.contains("$0.0123"), "{expanded_text}");
    assert!(
        crate::tui::ui::input_ui::preview_overscroll_line(&data, 100)
            .to_string()
            .contains("$0.0123")
    );
    assert!(expanded_text.contains("12.3K in + 678 out"));

    let compact_text = lines_text(&render_usage_compact(&usage, 40, false, None));
    assert!(compact_text.contains("$0.0123"), "{compact_text}");
    assert!(compact_text.contains("12.3K in + 678 out"));
}

#[test]
fn cost_based_usage_keeps_partial_and_unpriced_tokens_in_both_layouts() {
    for (tokens_partial, input_tokens, output_tokens, note, counts) in [
        (true, 0, 0, "partial tokens", "? in + ? out"),
        (true, 1234, 0, "partial tokens", "1.2K in + ? out"),
        (true, 0, 42, "partial tokens", "? in + 42 out"),
        (true, 1234, 42, "partial tokens", "1.2K in + 42 out"),
        (false, 1234, 42, "price unknown", "1.2K in + 42 out"),
        (false, 1234, 0, "price unknown", "1.2K in + 0 out"),
    ] {
        let mut data = InfoWidgetData {
            usage_info: Some(UsageInfo {
                provider: UsageProvider::CostBased,
                available: false,
                input_tokens,
                output_tokens,
                tokens_partial,
                total_cost: 1.25,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(!data.is_empty());
        assert!(data.has_data_for(WidgetKind::UsageLimits));
        assert_eq!(
            calculate_widget_height(WidgetKind::UsageLimits, &data, 29, 8),
            3
        );
        let inner = Rect::new(0, 0, 40, 8);
        let standalone = render_usage_widget(&data, inner);
        data.upstream_provider = Some("upstream".into());
        assert!(data.has_data_for(WidgetKind::Overview));
        let overview = render_sections(&data, inner, 0);
        let layout = compute_page_layout(&data, 40, 8);
        assert_eq!(layout.max_page_height as usize, overview.len());
        for text in [lines_text(&standalone.all_lines()), lines_text(&overview)] {
            assert!(text.contains(note) && text.contains(counts), "{text}");
            assert!(!text.contains("% output"), "{text}");
        }
    }
}

#[test]
fn cost_based_usage_compacts_to_one_row_including_hosted_key_prefix() {
    use crate::tui::info_widget_overview::render_overview_usage;

    for (tokens_partial, label) in [(true, "partial"), (false, "price")] {
        let data = InfoWidgetData {
            provider_name: Some("serverless".into()),
            auth_method: AuthMethod::OpenAIApiKey,
            usage_info: Some(UsageInfo {
                provider: UsageProvider::CostBased,
                tokens_partial,
                input_tokens: 1234,
                output_tokens: 42,
                ..Default::default()
            }),
            ..Default::default()
        };
        for width in 0..=50 {
            let rows = render_overview_usage(&data, width);
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert!(row.width() <= usize::from(width), "width={width}: {row}");
            if width >= 27 {
                let text = row.to_string();
                assert!(
                    text.starts_with("API key · ") && text.contains(label),
                    "{text}"
                );
                assert!(text.contains("1.2K") && text.contains("42"), "{text}");
            }
        }
    }
}

#[test]
fn cost_based_usage_without_any_report_does_not_invent_tokens() {
    let data = InfoWidgetData {
        usage_info: Some(UsageInfo {
            provider: UsageProvider::CostBased,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(data.is_empty());
    assert!(!data.has_data_for(WidgetKind::UsageLimits));
    assert!(render_usage_widget(&data, Rect::new(0, 0, 40, 4)).is_empty());
    assert_eq!(compute_page_layout(&data, 40, 8).max_page_height, 0);
}
