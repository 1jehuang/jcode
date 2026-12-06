use crate::tui::info_widget::{InfoWidgetData, render_model_widget};
use ratatui::layout::Rect;

#[test]
fn model_widget_keeps_transport_row_and_retains_runtime_details() {
    let data = InfoWidgetData {
        model: Some("gpt-5.3-codex".to_string()),
        provider_name: Some("openai".to_string()),
        connection_type: Some("websocket".to_string()),
        upstream_provider: Some("fireworks".to_string()),
        ..Default::default()
    };
    let text = render_model_widget(&data, Rect::new(0, 0, 40, 10))
        .all_lines()
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.as_ref())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    // This fork keeps the transport row in the runtime widget, so the
    // connection type stays visible alongside the upstream route.
    assert!(text.contains("websocket"), "{text}");
    assert!(text.contains("via fireworks"), "{text}");
}
