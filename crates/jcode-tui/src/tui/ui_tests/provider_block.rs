use super::*;
use jcode_core::provider_block::ProviderBlock;
use jcode_tui_style::theme::warning_color;

#[test]
fn provider_block_history_has_a_single_warning_heading_and_a_diagnostic_copy_target() {
    let _guard = viewport_snapshot_test_lock();
    let raw = "invalid_request (cyber_policy): private provider diagnostic";
    for centered_mode in [true, false] {
        for width in [12, 24, 26, 48, 100] {
            let state = TestState {
                centered_mode,
                display_messages: vec![DisplayMessage::error(raw)],
                ..Default::default()
            };
            let body = prepare::prepare_body(&state, width, false);
            let rows = wrapped_row_texts(&body);
            let title = rows[0].trim_start();
            assert!(title.starts_with(ProviderBlock::SYMBOL));
            assert!(title.ends_with('…') || title.ends_with(ProviderBlock::TITLE));
            assert!(body.wrapped_lines[0].spans.iter().any(|span| {
                span.style.fg == Some(warning_color())
                    && span.style.add_modifier.contains(Modifier::BOLD)
            }));
            assert!(
                body.wrapped_lines
                    .iter()
                    .all(|line| line.width() < width as usize),
                "{rows:?}"
            );
            assert_eq!(body.raw_plain_lines.len(), 2);
            assert_eq!(
                body.raw_plain_lines[1].trim(),
                ProviderBlock::CyberPolicy.detail()
            );
            assert!(!rows.join("").contains("private"));
            assert_eq!(body.copy_targets.len(), 1);
            let copy = &body.copy_targets[0];
            assert_eq!(copy.kind, CopyTargetKind::Error);
            assert_eq!(copy.content.as_ref(), raw);
            assert_eq!(
                (copy.start_line, copy.badge_line, copy.end_line),
                (0, 0, rows.len())
            );
        }
    }
}

#[test]
fn provider_block_rendering_is_scoped_to_errors_and_structured_notices() {
    let _guard = viewport_snapshot_test_lock();
    let quoted = "invalid_request (cyber_policy): rejected";
    let mut notice = DisplayMessage::system("[guardrail] Declined");
    notice.title = Some(ProviderBlock::Refusal.detail().into());
    let state = TestState {
        display_messages: vec![
            DisplayMessage::user(quoted),
            DisplayMessage::assistant(quoted),
            DisplayMessage::system(quoted),
            notice,
            DisplayMessage::error("Connection refused"),
        ],
        ..Default::default()
    };
    let body = prepare::prepare_body(&state, 100, false);
    let text = wrapped_row_texts(&body).join("\n");
    assert_eq!(text.matches(ProviderBlock::TITLE).count(), 1, "{text}");
    assert!(text.contains(ProviderBlock::Refusal.detail()));
    assert!(!text.contains("[guardrail]"));
    assert!(text.contains("✗ Connection refused"));
    assert_eq!(body.copy_targets.len(), 2);
    assert_eq!(body.copy_targets[0].content.as_ref(), "Declined");
    assert_eq!(body.copy_targets[1].content.as_ref(), "Connection refused");
}
