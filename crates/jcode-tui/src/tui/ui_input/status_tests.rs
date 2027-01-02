use super::*;
use ratatui::style::Modifier;

fn background_row(
    label: &str,
    status: crate::tui::BackgroundTaskRowStatus,
) -> crate::tui::BackgroundTaskRow {
    crate::tui::BackgroundTaskRow {
        task_id: label.into(),
        label: label.into(),
        percent: None,
        status,
        completed_at: None,
    }
}

#[test]
fn background_status_keeps_all_running_intents_after_launch_returns() {
    use crate::tui::BackgroundTaskRowStatus::*;
    let tasks = [
        background_row("Run tests", Running),
        background_row("Build app", Running),
        background_row("Already done", Completed),
        background_row("Old failure", Failed),
    ];
    let text = status_with_background_tasks(Line::from("thinking…"), &tasks, 120, true).to_string();
    assert_eq!(text, "thinking… · bg 2: Run tests · Build app");
    let idle = status_with_background_tasks(Line::from("idle tip"), &tasks, 120, false).to_string();
    assert_eq!(idle, "bg 2: Run tests · Build app");
    assert_eq!(
        status_with_background_tasks(Line::from("thinking…"), &tasks[2..], 120, true).to_string(),
        "thinking…"
    );
}

#[test]
fn background_status_fits_unicode_cells_and_keeps_background_visible() {
    let tasks = [background_row(
        "Run 界\n tests\tand more",
        crate::tui::BackgroundTaskRowStatus::Running,
    )];
    for width in 0..120 {
        for processing in [false, true] {
            let line = status_with_background_tasks(
                Line::from("foreground 界 intent ".repeat(10)),
                &tasks,
                width,
                processing,
            );
            assert!(line.width() <= width, "width={width}: {line}");
            let text = line.to_string();
            assert!(!text.contains('\n') && !text.contains('\t'), "{text}");
            if width >= 24 {
                assert!(text.contains("bg 1:"), "width={width}: {text}");
            }
        }
    }
}

#[test]
fn overscroll_directory_transition_only_shows_real_moves() {
    assert_eq!(
        overscroll_directory_transition(None, Some("/a/start")),
        Some("/a/start".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start/"), Some("/a/start")),
        Some("/a/start".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start"), Some("/b/current")),
        Some("/a/start → /b/current".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/a/start"), None),
        None
    );
    assert_eq!(
        overscroll_directory_transition(Some("/"), Some("/b")),
        Some("/ → /b".into())
    );
    assert_eq!(
        overscroll_directory_transition(Some("/one/a/b"), Some("/two/a/b")),
        Some("/one/a/b → /two/a/b".into())
    );
}

#[test]
fn overscroll_directory_transition_fits_unicode_terminal_widths() {
    let data = crate::tui::info_widget::InfoWidgetData {
        original_working_dir: Some("/projects/起点".into()),
        working_dir: Some("/projects/現在".into()),
        ..Default::default()
    };
    let wide = preview_overscroll_line(&data, 100);
    let text = wide
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.contains("/projects/起点 → /projects/現在"), "{text}");
    for width in 0..80 {
        assert!(preview_overscroll_line(&data, width).width() <= width as usize);
    }
}

#[test]
fn image_tags_are_colored_without_changing_input_geometry() {
    for width in [3, 8, 80] {
        let input = "界 [image 1] hi [video 22]";
        let (lines, cursor_line, cursor_col) = wrap_input_text_with_images(
            input,
            input.len(),
            width,
            "1",
            "> ",
            Color::White,
            3,
            &|kind, number| matches!((kind, number), ("image", 1) | ("video", 22)),
        );
        let segments = wrap_input_segments(input, width);
        let mut highlighted = String::new();
        for (index, line) in lines.iter().enumerate() {
            let prefix = if index == 0 { 2 } else { 1 };
            let spans = &line.spans[prefix..];
            assert_eq!(
                spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>(),
                segments[index].text
            );
            for span in spans {
                if span.style.fg == Some(rgb(102, 204, 221)) {
                    assert!(span.style.add_modifier.contains(Modifier::BOLD));
                    highlighted.push_str(&span.content);
                }
            }
        }
        assert_eq!(highlighted, "[image 1][video 22]");
        assert_eq!(cursor_line, segments.len() - 1);
        assert_eq!(cursor_col, segments.last().unwrap().display_width);
    }
}

#[test]
fn malformed_image_tags_remain_plain_text() {
    let input = "[image ] [image x] [video 1 [image ２] [video x]";
    let (lines, _, _) = wrap_input_text(input, 0, 80, "1", "> ", Color::White, 3);
    assert!(
        lines[0].spans[2..]
            .iter()
            .all(|span| span.style == Style::default())
    );
}

#[test]
fn image_tags_warn_when_payload_is_missing() {
    let input = "[image 1] [image 2] [image 0] [image 999999999999999999999999999999]";
    let (lines, _, _) =
        wrap_input_text_with_images(input, 0, 100, "1", "> ", Color::White, 3, &|_, number| {
            number == 2
        });
    let tags: Vec<_> = lines[0]
        .spans
        .iter()
        .filter(|span| span.content.starts_with("[image"))
        .collect();
    assert_eq!(tags.len(), 4);
    for (index, tag) in tags.iter().enumerate() {
        assert_eq!(
            tag.style.fg,
            Some(if index == 1 {
                rgb(102, 204, 221)
            } else {
                rgb(255, 193, 7)
            })
        );
    }
}

#[test]
fn live_processing_line_uses_real_tokens_transport_and_tool_intent() {
    let mut status = crate::protocol::SwarmLiveStatus {
        phase: "running_tool".into(),
        elapsed_ms: 12_300,
        input_tokens: Some(12_345),
        output_tokens: Some(456),
        connection_type: Some("websocket/persistent-reuse".into()),
        tool_name: Some("bash".into()),
        tool_intent: Some("Verify 界\noutput".into()),
        ..Default::default()
    };
    let line = live_processing_status_line(&status, Some(0.0), "⠋");
    let text = line.to_string();
    assert!(
        text.contains("running bash… 12s · Verify 界 output"),
        "{text}"
    );
    let narrow = jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, 24);
    assert!(narrow.to_string().contains("12s"), "{narrow}");
    assert!(narrow.width() <= 24);
    assert!(
        text.contains("↑12k ↓456") && text.contains("existing websocket") && text.contains("12s"),
        "{text}"
    );
    assert_eq!(line.spans[0].style.fg, Some(ai_color()));
    assert!(!text.contains('\n'));
    status.phase = "streaming".into();
    status.output_tps_milli = Some(12_500);
    status.status_detail = Some("opening websocket".into());
    let streaming_line = live_processing_status_line(&status, None, "⠋");
    let streaming_text = streaming_line.to_string();
    assert!(
        streaming_text.contains("streaming…") && streaming_text.contains("12.5 tps"),
        "{streaming_text}"
    );
    assert!(
        !streaming_text.contains("opening websocket"),
        "stale websocket-opening detail should not show once streaming: {streaming_text}"
    );
    let stalled_line = live_processing_status_line(&status, Some(5.0), "⠋");
    assert_eq!(stalled_line.spans[1].style.fg, Some(rgb(255, 193, 7)));
    status.stream_message_ended = true;
    let finalizing_text = live_processing_status_line(&status, Some(5.0), "⠋").to_string();
    assert!(!finalizing_text.contains("finalizing"), "{finalizing_text}");
    assert!(
        finalizing_text.contains("response received, waiting for server…"),
        "{finalizing_text}"
    );
    status.status_detail = Some(crate::protocol::turn_step_detail("saving response"));
    let step_text = live_processing_status_line(&status, Some(5.0), "⠋").to_string();
    assert!(step_text.contains("saving response…"), "{step_text}");
    assert!(!step_text.contains("turn-step"), "{step_text}");
    status.stream_message_ended = false;
    status.status_detail = None;
    status.input_tokens = None;
    status.output_tokens = None;
    status.connection_type = None;
    let text = live_processing_status_line(&status, None, "⠋").to_string();
    assert!(!text.contains('↑') && !text.contains("websocket"));
    status.phase = "stopped".into();
    status.stop_reason = Some("Rate limit\nretry later".into());
    let text = live_processing_status_line(&status, None, "⠋").to_string();
    assert!(text.contains("Rate limit retry later") && !text.contains('⠋'));
}

#[test]
fn overscroll_merges_cloud_machine_with_dir_and_fits_narrow() {
    let text =
        |spans: &[Span<'static>]| spans.iter().map(|s| s.content.as_ref()).collect::<String>();
    let facts = OverscrollFacts {
        machine: Some("jcode-cloud".into()),
        dir: Some("~/jcode".into()),
        branch: None,
        git: None,
        context: None,
        cost: None,
        account_remaining: None,
        auth: None,
        provider: None,
        model: Some("Opus".into()),
        effort: None,
    };
    let (wide, _) = overscroll_fit_facts(&facts, 80);
    assert_eq!(text(&wide), "☁ jcode-cloud:~/jcode Opus");
    let (narrow, fit) = overscroll_fit_facts(&facts, 14);
    assert!(fit);
    assert_eq!(text(&narrow), "☁ ~/jcode Opus");
    let (tiny, _) = overscroll_fit_facts(&facts, 12);
    assert_eq!(text(&tiny), "☁ jcode Opus");
    let local = OverscrollFacts {
        machine: None,
        ..facts
    };
    let (spans, _) = overscroll_fit_facts(&local, 80);
    assert!(!text(&spans).contains('☁'));
}
#[test]
fn overscroll_context_shows_small_bar_and_counts_and_compacts_when_narrow() {
    let facts = OverscrollFacts {
        machine: None,
        dir: Some("~/jcode".into()),
        branch: None,
        git: None,
        context: Some((74_000, 256_000)),
        cost: None,
        account_remaining: None,
        auth: None,
        provider: None,
        model: Some("Opus".into()),
        effort: None,
    };
    for width in [16, 40, 200] {
        let (spans, fits) = overscroll_fit_facts(&facts, width);
        let text: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert!(fits, "{width}: {text}");
        assert!(text.contains("29%"), "{width}: {text}");
        if width >= 40 {
            assert!(text.contains("74k/256k ▰▱▱▱ 29% used"), "{width}: {text}");
        } else {
            assert!(!text.contains("74k"), "{width}: {text}");
            assert!(!text.contains('▰') && !text.contains('▱'));
        }
    }
    for (used, limit, expected, color) in [
        (0, 0, "0%", rgb(100, 200, 100)),
        (50, 100, "50%", rgb(255, 200, 100)),
        (80, 100, "80%", rgb(255, 100, 100)),
        (200, 100, "100%", rgb(255, 100, 100)),
    ] {
        let span = overscroll_context_percentage(used, limit);
        assert_eq!(span.content, expected);
        assert_eq!(span.style.fg, Some(color));
    }
}

#[test]
fn overscroll_cost_distinguishes_free_estimated_and_incomplete_usage() {
    use crate::tui::info_widget::{AuthMethod, InfoWidgetData, UsageInfo, UsageProvider};

    for (available, tokens_partial, total_cost, estimated_output_cost, expected) in [
        (true, false, 0.0, 0.0, "$0.0000 est."),
        (true, false, 0.00001, 0.0, "<$0.0001 est."),
        (true, false, 1.25, 0.0, "$1.2500 est."),
        (true, false, 1.25, 0.5, "~$1.7500 est."),
        (false, false, 0.0, 0.0, "price unknown"),
        (false, false, 1.25, 0.5, "price unknown"),
        (false, true, 1.25, 0.5, "partial tokens"),
        (true, true, 1.25, 0.0, "partial tokens"),
        (true, false, -1.0, 0.0, "price unknown"),
        (true, false, f32::NAN, 0.0, "price unknown"),
        (true, false, 1.25, f32::INFINITY, "price unknown"),
    ] {
        let data = InfoWidgetData {
            provider_name: Some("模型".into()),
            auth_method: AuthMethod::ApiKey,
            usage_info: Some(UsageInfo {
                provider: UsageProvider::CostBased,
                input_tokens: 123,
                output_tokens: 45,
                available,
                tokens_partial,
                total_cost,
                estimated_output_cost,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(overscroll_cost(&data).as_deref(), Some(expected));
        assert!(
            preview_overscroll_line(&data, 80)
                .to_string()
                .contains(expected)
        );
        for width in 0..=40 {
            let line = preview_overscroll_line(&data, width);
            assert!(line.width() <= usize::from(width), "width={width}: {line}");
            let text = line.to_string();
            // A narrow line may drop the cost, but never its estimate marker alone.
            if text.contains('$') {
                assert!(expected.contains('$') && text.contains(expected), "{text}");
            }
        }
    }
}

#[test]
fn overscroll_account_remaining_uses_available_matching_subscription_limits() {
    use crate::tui::info_widget::{AuthMethod, InfoWidgetData, UsageInfo, UsageProvider};
    let mut data = InfoWidgetData::default();
    assert_eq!(overscroll_account_remaining(&data), None);
    data.auth_method = AuthMethod::OpenAIOAuth;
    data.usage_info = Some(UsageInfo {
        provider: UsageProvider::OpenAI,
        available: true,
        five_hour: 0.25,
        seven_day: 0.60,
        ..Default::default()
    });
    assert_eq!(overscroll_account_remaining(&data), Some(40));
    data.usage_info.as_mut().unwrap().spark = Some(0.8);
    assert_eq!(overscroll_account_remaining(&data), Some(20));
    data.usage_info.as_mut().unwrap().available = false;
    assert_eq!(overscroll_account_remaining(&data), None);
    data.usage_info.as_mut().unwrap().limit_reached = true;
    assert_eq!(overscroll_account_remaining(&data), Some(0));
    data.auth_method = AuthMethod::OpenAIApiKey;
    assert_eq!(overscroll_account_remaining(&data), None);
    data.auth_method = AuthMethod::AnthropicOAuth;
    assert_eq!(overscroll_account_remaining(&data), None);
    let info = data.usage_info.as_mut().unwrap();
    info.provider = UsageProvider::Anthropic;
    info.available = true;
    info.limit_reached = false;
    info.spark = None;
    assert_eq!(overscroll_account_remaining(&data), Some(40));
    data.usage_info.as_mut().unwrap().five_hour = f32::NAN;
    assert_eq!(overscroll_account_remaining(&data), None);
}

#[test]
fn overscroll_context_formats_small_and_large_token_counts() {
    for (tokens, expected) in [
        (0, "0"),
        (999, "999"),
        (1_234, "1.2k"),
        (74_000, "74k"),
        (256_000, "256k"),
        (1_000_000, "1.0M"),
    ] {
        assert_eq!(overscroll_format_tokens(tokens), expected);
    }
}

#[test]
fn reset_status_hint_requires_openai_oauth_and_fresh_exhausted_account() {
    use crate::tui::info_widget::AuthMethod;
    let mut usage = crate::usage::OpenAIUsageData {
        openai_reset_credits: Some(crate::usage::OpenAiResetCredits {
            available_count: 2,
            available_expirations: Vec::new(),
            account_label: Some("work".into()),
            ordinary_usage_allowed: Some(false),
        }),
        fetched_at: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        Some("2 resets available · expiry unknown · /reset".to_owned())
    );
    for auth in [
        AuthMethod::OpenAIApiKey,
        AuthMethod::AnthropicOAuth,
        AuthMethod::Unknown,
    ] {
        assert_eq!(openai_reset_status_hint(auth, &usage, Some("work")), None);
    }
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("other")),
        None
    );
    usage
        .openai_reset_credits
        .as_mut()
        .unwrap()
        .ordinary_usage_allowed = Some(true);
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        None
    );
    usage
        .openai_reset_credits
        .as_mut()
        .unwrap()
        .ordinary_usage_allowed = Some(false);
    usage.fetched_at = None;
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, Some("work")),
        None
    );
}

#[test]
fn reset_status_hint_lists_each_expiry_and_marks_missing_metadata() {
    use crate::tui::info_widget::AuthMethod;
    let mut usage = crate::usage::OpenAIUsageData {
        openai_reset_credits: Some(crate::usage::OpenAiResetCredits {
            available_count: 4,
            available_expirations: vec![
                Some("2099-05-01T03:30:00+03:00".into()),
                Some("2099-06-01T00:00:00Z".into()),
                Some("not-a-date".into()),
            ],
            account_label: None,
            ordinary_usage_allowed: Some(false),
        }),
        fetched_at: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).unwrap(),
        format!(
            "4 resets available · expires in {} · /reset",
            crate::usage::format_reset_time("2099-05-01T00:30:00Z")
        )
    );
    let credits = usage.openai_reset_credits.as_mut().unwrap();
    credits.available_count = 1;
    credits.available_expirations = vec![None];
    assert_eq!(
        openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).unwrap(),
        "1 reset available · expiry unknown · /reset"
    );
    usage.openai_reset_credits.as_mut().unwrap().available_count = 0;
    assert!(openai_reset_status_hint(AuthMethod::OpenAIOAuth, &usage, None).is_none());
}

#[test]
fn swarm_effort_model_status_uses_shared_label() {
    assert_eq!(
        overscroll_short_reasoning("swarm"),
        Some(crate::tui::app::effort_display_label("swarm"))
    );
    assert_eq!(overscroll_short_reasoning(" high "), Some("high"));
    assert_eq!(overscroll_short_reasoning(" "), None);
}

#[test]
fn running_tool_header_emphasizes_detail_over_tool_name() {
    let accent = Color::Rgb(12, 34, 56);
    let spans = running_tool_header_spans("*", "bash", "2m 5s", Some("cargo test"), accent);

    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content.as_ref(), "*");
    assert_eq!(spans[0].style.fg, Some(accent));
    assert_eq!(spans[1].content.as_ref(), " running bash… 2m 5s");
    assert_eq!(spans[1].style.fg, Some(dim_color()));
    assert!(!spans[1].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(spans[2].content.as_ref(), " · cargo test");
    assert_eq!(spans[2].style.fg, Some(accent));
    assert!(spans[2].style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn visual_line_move_follows_soft_wrapped_rows() {
    // 20 chars, width 10 => two visual rows, no newline in the input.
    let input = "abcdefghijklmnopqrst";
    // Cursor at col 3 of row 1 (char 13) moving up lands on col 3 of row 0.
    assert_eq!(visual_line_move(input, 13, 10, -1), Some(3));
    // And back down again.
    assert_eq!(visual_line_move(input, 3, 10, 1), Some(13));
    // Already on the first/last row => None so history recall can take over.
    assert_eq!(visual_line_move(input, 3, 10, -1), None);
    assert_eq!(visual_line_move(input, 13, 10, 1), None);
}

#[test]
fn visual_line_move_clamps_to_shorter_target_row() {
    let input = "abcdefghij\nxy";
    // Cursor at end of the short second row, up goes to col 2 of row 0.
    assert_eq!(visual_line_move(input, input.len(), 10, -1), Some(2));
    // From far along row 0, down clamps to the end of the short row.
    assert_eq!(visual_line_move(input, 8, 10, 1), Some(input.len()));
}

#[test]
fn overscroll_provider_display_is_credential_neutral() {
    // The credential (OAuth vs API key) is reported by the adjacent auth
    // chip from canonical resolution; the provider name must not bake in a
    // credential or the two can contradict (e.g. "Claude OAuth · API key").
    assert_eq!(overscroll_provider_display("claude"), "Claude");
    assert_eq!(overscroll_provider_display("anthropic"), "Anthropic");
    assert!(!overscroll_provider_display("claude").contains("OAuth"));
    assert!(!overscroll_provider_display("anthropic").contains("API"));
}

#[test]
fn session_history_warning_is_clear_and_occasional() {
    assert!(occasional_session_history_warning(249_999, 0, None, 100, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, None, 63, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, None, 100, 10).is_none());
    assert!(occasional_session_history_warning(199_999, 0, Some(200_000), 100, 0).is_none());
    assert!(occasional_session_history_warning(300_000, 0, Some(400_000), 100, 0).is_none());
    assert!(occasional_session_history_warning(450_000, 0, Some(400_000), 100, 0).is_none());

    let warning = occasional_session_history_warning(2_500_000, 4, Some(500_000), 100, 0)
        .expect("large sessions should get a brief reminder");
    assert!(warning.contains("Session history: 2.5M tokens processed and 4 compacts"));
    assert!(warning.contains("/clear starts fresh context"));
    assert!(!warning.contains("Context usage"));
}

#[test]
fn command_suggestion_window_start_scrolls_after_visible_limit() {
    let limit = app::COMMAND_SUGGESTION_VISIBLE_LIMIT;
    assert_eq!(command_suggestion_window_start(0, limit + 3), 0);
    assert_eq!(command_suggestion_window_start(limit - 1, limit + 3), 0);
    assert_eq!(command_suggestion_window_start(limit, limit + 3), 1);
    assert_eq!(command_suggestion_window_start(limit + 2, limit + 3), 3);
}

#[test]
fn command_suggestions_overlay_prefers_space_below_input() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 10, 80, 1);

    assert_eq!(
        command_suggestions_overlay_rect(input_area, 3, frame),
        Some(Rect::new(0, 11, 80, 3))
    );
}

#[test]
fn command_suggestions_overlay_flips_above_at_terminal_bottom() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 19, 80, 1);

    assert_eq!(
        command_suggestions_overlay_rect(input_area, 3, frame),
        Some(Rect::new(0, 16, 80, 3))
    );
}

#[test]
fn command_suggestions_overlay_handles_zero_lines_and_no_space() {
    let frame = Rect::new(0, 0, 80, 20);
    let input_area = Rect::new(0, 10, 80, 1);
    assert_eq!(command_suggestions_overlay_rect(input_area, 0, frame), None);

    // Input fills the whole frame: nowhere to float, so no popover.
    let full = Rect::new(0, 0, 80, 20);
    assert_eq!(command_suggestions_overlay_rect(full, 3, frame), None);
}

#[test]
fn batch_progress_spans_use_batch_chroma_for_initial_count() {
    let mut spans = Vec::new();
    let anim_color = rgb(12, 34, 56);

    append_batch_progress_spans(&mut spans, anim_color, None, Some(3));

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · 0/3 done");
    assert_eq!(spans[0].style.fg, Some(anim_color));
    assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
}

#[test]
fn batch_progress_spans_make_last_completed_explicit() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 1,
            last_completed: Some("read".to_string()),
            running: Vec::new(),
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 1/3 done");
    assert_eq!(spans[1].content.as_ref(), " · last done: read");
}

#[test]
fn batch_progress_spans_hide_last_completed_when_batch_finished() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 3,
            last_completed: Some("read".to_string()),
            running: Vec::new(),
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · 3/3 done");
}

#[test]
fn batch_progress_spans_show_running_subcall_detail() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 2,
            completed: 0,
            last_completed: None,
            running: vec![crate::message::ToolCall {
                id: "batch-1-bash".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({"command": "cargo test -p jcode"}),
                intent: None,
                thought_signature: None,
            }],
            subcalls: Vec::new(),
        }),
        Some(2),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 0/2 done");
    assert_eq!(spans[1].content.as_ref(), " · running: #1 bash");
}

#[test]
fn batch_progress_spans_show_multiple_running_subcalls() {
    let mut spans = Vec::new();

    append_batch_progress_spans(
        &mut spans,
        rgb(120, 130, 140),
        Some(crate::bus::BatchProgress {
            session_id: "s".to_string(),
            tool_call_id: "tc".to_string(),
            total: 3,
            completed: 0,
            last_completed: None,
            running: vec![
                crate::message::ToolCall {
                    id: "batch-2-grep".to_string(),
                    name: "grep".to_string(),
                    input: serde_json::json!({"pattern": "foo", "path": "src"}),
                    intent: None,
                    thought_signature: None,
                },
                crate::message::ToolCall {
                    id: "batch-1-bash".to_string(),
                    name: "bash".to_string(),
                    input: serde_json::json!({"command": "cargo build --release --workspace"}),
                    intent: None,
                    thought_signature: None,
                },
                crate::message::ToolCall {
                    id: "batch-3-read".to_string(),
                    name: "read".to_string(),
                    input: serde_json::json!({"file_path": "README.md"}),
                    intent: None,
                    thought_signature: None,
                },
            ],
            subcalls: Vec::new(),
        }),
        Some(3),
    );

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), " · 0/3 done");
    assert_eq!(spans[1].content.as_ref(), " · running: #1 bash +2");
}

#[test]
fn connection_phase_waiting_label_is_generic_response_wait() {
    assert_eq!(
        connection_phase_label(&ConnectionPhase::WaitingForResponse),
        "waiting for response"
    );
}

#[test]
fn streaming_liveness_label_shows_quiet_stream_warning_before_message_end() {
    assert_eq!(
        streaming_liveness_label("4.2s".to_string(), Some(3.4), false),
        "(no tokens 3s) · 4.2s"
    );
    assert_eq!(
        streaming_liveness_label("12.0s".to_string(), Some(12.1), false),
        "(stalled 12s) · 12.0s"
    );
}

#[test]
fn streaming_liveness_label_suppresses_quiet_stream_warning_after_message_end() {
    assert_eq!(
        streaming_liveness_label("4.2s".to_string(), Some(3.4), true),
        "4.2s"
    );
    assert_eq!(
        streaming_liveness_label("12.0s".to_string(), Some(12.1), true),
        "12.0s"
    );
}

#[test]
fn streaming_status_spans_keep_spinner_while_finalizing() {
    let spans = streaming_status_spans("⠋", "4.2s".to_string(), false, false, " · +1 queued");

    assert_eq!(spans.len(), 3);
    assert_eq!(spans[0].content.as_ref(), "⠋");
    assert_eq!(spans[1].content.as_ref(), " 4.2s");
    assert_eq!(spans[2].content.as_ref(), " · +1 queued");
}

#[test]
fn streaming_status_spans_keep_spinner_after_message_end_while_finalizing() {
    let spans = streaming_status_spans("⠋", "finalizing".to_string(), true, false, "");

    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0].content.as_ref(), "⠋");
    assert_eq!(spans[1].content.as_ref(), " finalizing");
}

#[test]
fn push_queued_suffix_appends_only_when_present() {
    let mut spans: Vec<Span<'static>> = Vec::new();
    push_queued_suffix(&mut spans, "");
    assert!(spans.is_empty(), "empty suffix should add no span");

    push_queued_suffix(&mut spans, " · +2 queued");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].content.as_ref(), " · +2 queued");
    assert_eq!(spans[0].style.fg, Some(queued_color()));
}

#[test]
fn display_connection_type_uses_reader_friendly_labels() {
    assert_eq!(display_connection_type("https/sse"), "https");
    assert_eq!(
        display_connection_type("websocket/persistent-fresh"),
        "websocket"
    );
    assert_eq!(
        display_connection_type("websocket/persistent-reuse"),
        "existing websocket"
    );
}

#[test]
fn normalize_status_detail_uses_reader_friendly_labels() {
    assert_eq!(
        normalize_status_detail("fresh websocket").as_deref(),
        Some("opening websocket")
    );
    assert_eq!(
        normalize_status_detail("reusing websocket").as_deref(),
        Some("using existing websocket")
    );
    assert_eq!(
        normalize_status_detail("websocket healthcheck").as_deref(),
        Some("verifying websocket")
    );
    assert_eq!(
        normalize_status_detail("https fallback").as_deref(),
        Some("using https fallback")
    );
}

#[test]
fn collect_transport_context_labels_dedupes_overlapping_transport_text() {
    assert_eq!(
        collect_transport_context_labels(
            normalize_status_detail("reusing websocket"),
            Some(display_connection_type("websocket/persistent-reuse")),
            Some("OpenRouter".to_string())
        ),
        vec![
            "using existing websocket".to_string(),
            "via OpenRouter".to_string()
        ]
    );

    assert_eq!(
        collect_transport_context_labels(
            normalize_status_detail("https fallback"),
            Some(display_connection_type("https/sse")),
            None,
        ),
        vec!["using https fallback".to_string()]
    );
}

#[test]
fn composer_mode_detects_shell_input_before_commands() {
    assert_eq!(
        composer_mode(" ! cargo test ", false),
        ComposerMode::ShellLocal
    );
    assert_eq!(
        composer_mode("! cargo test", true),
        ComposerMode::ShellRemote
    );
    assert_eq!(composer_mode(" /help", false), ComposerMode::SlashCommand);
    assert_eq!(composer_mode("hello", false), ComposerMode::Chat);
}

#[test]
fn shell_mode_hint_reflects_execution_target() {
    assert_eq!(
        shell_mode_hint(ComposerMode::ShellLocal),
        Some("  shell mode · Enter runs locally")
    );
    assert_eq!(
        shell_mode_hint(ComposerMode::ShellRemote),
        Some("  shell mode · Enter runs on server")
    );
    assert_eq!(shell_mode_hint(ComposerMode::Chat), None);
}

#[test]
fn shell_mode_color_is_distinct() {
    assert_eq!(shell_mode_color(), rgb(110, 214, 151));
}

#[test]
fn normalize_repaint_sensitive_notice_text_drops_warning_variation_selector() {
    assert_eq!(
        normalize_repaint_sensitive_notice_text("⚠️ File activity: read lines 1-9"),
        "⚠ File activity: read lines 1-9"
    );
    assert_eq!(
        normalize_repaint_sensitive_notice_text("all clear"),
        "all clear"
    );
}

fn voice_preview(recording: bool, levels: Vec<f32>) -> crate::tui::VoiceComposerPreview {
    crate::tui::VoiceComposerPreview {
        recording,
        elapsed_secs: 7,
        levels,
        live: "hello world".into(),
        hint: "Ctrl+Space send · Esc cancel".into(),
    }
}

fn line_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn voice_waveform_row_never_exceeds_width() {
    use unicode_width::UnicodeWidthStr;
    let preview = voice_preview(true, vec![0.1; 64]);
    for width in [0usize, 5, 12, 20, 40, 80, 200] {
        let text = line_text(&voice_waveform_line(&preview, width));
        assert!(text.width() <= width.max(1), "width {width}: {text:?}");
    }
    let wide = line_text(&voice_waveform_line(&preview, 120));
    assert!(
        wide.contains("0:07") && wide.contains("Esc cancel"),
        "{wide}"
    );
    let narrow = line_text(&voice_waveform_line(&preview, 20));
    assert!(!narrow.contains("Esc"), "hint dropped first: {narrow}");
    let transcribing = line_text(&voice_waveform_line(&voice_preview(false, vec![]), 80));
    assert!(transcribing.contains("Transcribing"), "{transcribing}");
}

#[test]
fn voice_waveform_is_newest_on_the_right_and_padded() {
    let preview = voice_preview(true, vec![0.0, 0.0, 1.0]);
    let text = line_text(&voice_waveform_line(&preview, 40));
    assert!(text.contains('·'), "short history pads on the left: {text}");
    let wave_end = text.trim_end_matches(|c: char| !('\u{2800}'..='\u{28ff}').contains(&c));
    assert!(wave_end.ends_with('⣸'), "{text}");
}

#[test]
fn voice_ghost_text_wraps_after_input_without_moving_cursor() {
    let style = Style::default().italic();
    let (lines, cursor_line, cursor_col) = wrap_input_text_with_ghost(
        "fix",
        3,
        100,
        "1",
        "> ",
        Color::White,
        3,
        &|_, _| false,
        Some(("the bug", style)),
    );
    assert_eq!((cursor_line, cursor_col), (0, 3));
    let text = line_text(&lines[0]);
    assert!(text.ends_with("fix the bug"), "{text}");
    let ghost = lines[0].spans.last().unwrap();
    assert_eq!(ghost.content.as_ref(), " the bug");
    assert!(ghost.style.add_modifier.contains(Modifier::ITALIC));
}

#[test]
fn overscroll_omits_duplicate_trailing_effort_suffix_but_keeps_swarm() {
    let mut facts = OverscrollFacts {
        machine: None,
        dir: None,
        branch: None,
        git: None,
        context: None,
        cost: None,
        account_remaining: None,
        auth: None,
        provider: Some("Antigravity".to_string()),
        model: Some("Gemini 4 Neon Low".to_string()),
        effort: Some("low".to_string()),
    };
    let (spans, _) = overscroll_fit_facts(&facts, 80);
    let rendered: String = spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        rendered.contains("Gemini 4 Neon Low") && !rendered.contains("Gemini 4 Neon Low low"),
        "expected no duplicate effort suffix, got: {rendered}"
    );

    facts.effort = Some("medium".to_string());
    let (mismatched_spans, _) = overscroll_fit_facts(&facts, 80);
    let mismatched_rendered: String = mismatched_spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert!(
        mismatched_rendered.contains("Gemini 4 Neon Low")
            && !mismatched_rendered.contains("Gemini 4 Neon Low medium"),
        "expected no conflicting effort suffix on effort-named model, got: {mismatched_rendered}"
    );

    facts.effort = overscroll_short_reasoning("swarm").map(str::to_string);
    let (swarm_spans, _) = overscroll_fit_facts(&facts, 80);
    let swarm_rendered: String = swarm_spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        swarm_rendered.contains("Gemini 4 Neon Low")
            && swarm_rendered.contains(crate::tui::app::effort_display_label("swarm")),
        "expected swarm effort label to remain visible, got: {swarm_rendered}"
    );
}

#[test]
fn format_last_response_age_only_shows_at_least_one_minute() {
    use super::status_rendering::format_last_response_age;
    use std::time::Duration;

    assert_eq!(format_last_response_age(Duration::from_secs(0)), None);
    assert_eq!(format_last_response_age(Duration::from_secs(59)), None);
    assert_eq!(
        format_last_response_age(Duration::from_secs(60)).as_deref(),
        Some("1 min ago")
    );
    assert_eq!(
        format_last_response_age(Duration::from_secs(35 * 60 + 42)).as_deref(),
        Some("35 min ago")
    );
    assert_eq!(
        format_last_response_age(Duration::from_secs(3600)).as_deref(),
        Some("1h ago")
    );
    assert_eq!(
        format_last_response_age(Duration::from_secs(3600 + 15 * 60)).as_deref(),
        Some("1h 15m ago")
    );
    assert_eq!(
        format_last_response_age(Duration::from_secs(86_400)).as_deref(),
        Some("1d ago")
    );
    assert_eq!(
        format_last_response_age(Duration::from_secs(2 * 86_400 + 3 * 3600)).as_deref(),
        Some("2d 3h ago")
    );
}

#[test]
fn serverless_wait_reports_elapsed_not_stream_liveness() {
    let status = crate::protocol::SwarmLiveStatus {
        phase: "serverless_wait".into(),
        elapsed_ms: 106_000,
        ..Default::default()
    };
    let text = live_processing_status_line(&status, Some(106.0), "⠋").to_string();
    assert!(
        text.contains("waiting for serverless reply… 1m 46s"),
        "{text}"
    );
    assert!(!text.contains("streaming") && !text.contains("tps"));
}

#[test]
fn overscroll_route_outlives_optional_facts_at_every_width() {
    use crate::tui::info_widget::{AuthMethod, InfoWidgetData};
    for (provider, method, route) in [
        (
            "serverless",
            AuthMethod::OpenAIApiKey,
            "API key OpenAI GPT-6.3 Astra",
        ),
        (
            "openai",
            AuthMethod::OpenAIOAuth,
            "OAuth OpenAI GPT-6.3 Astra",
        ),
        (
            "openrouter",
            AuthMethod::OpenRouterApiKey,
            "API key OpenRouter GPT-6.3 Astra",
        ),
    ] {
        let data = InfoWidgetData {
            provider_name: Some(provider.into()),
            model: Some("gpt-6.3-astra".into()),
            reasoning_effort: Some("persistent".into()),
            working_dir: Some(format!("/home/test/{}", "界".repeat(64))),
            auth_method: method,
            ..Default::default()
        };
        for width in 0..=100u16 {
            let line = preview_overscroll_line(&data, width);
            assert!(line.width() <= width as usize, "{width}: {line}");
            if width as usize >= route.len() {
                assert!(line.to_string().contains(route), "{width}: {line}");
            } else if width >= 20 {
                assert!(line.to_string().contains("GPT"), "{width}: {line}");
            }
        }
    }
    assert_eq!(overscroll_truncate_label("界界界", 5), "界界…");
}

#[test]
fn caption_cells_show_score_and_do_not_wrap() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut terminal = Terminal::new(TestBackend::new(18, 2)).unwrap();
    for (score, expected, prefix) in [
        (None, Color::DarkGray, "Heard:"),
        (Some((0.12, false)), Color::DarkGray, "12% Heard:"),
        (Some((0.55, false)), Color::Yellow, "55% Heard:"),
        (Some((0.94, false)), Color::Yellow, "94% Heard:"),
        (Some((0.95, true)), Color::Green, "95% Trigger:"),
    ] {
        let row = crate::tui::JarvisCaption {
            id: 1,
            text: "界".repeat(40),
            score,
        };
        terminal
            .draw(|f| f.render_widget(Paragraph::new(caption_line(&row, 18)), f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        for (x, c) in prefix.chars().enumerate() {
            assert_eq!(buffer[(x as u16, 0)].symbol(), c.to_string());
            assert_eq!(buffer[(x as u16, 0)].fg, expected);
        }
        assert!((0..18).all(|x| buffer[(x, 1)].symbol() == " "));
    }
}

#[test]
fn overscroll_status_shows_model_name_not_the_routing_id() {
    // The line under the input is an indicator. Gateway deployment paths must
    // read as model names there, and the provider fact stays beside them.
    let data = crate::tui::info_widget::InfoWidgetData {
        model: Some(
            "fireworks_revolut-non-coding/accounts/revolut-non-coding/deployments/flash-2".into(),
        ),
        provider_name: Some("llmg-non-coding".into()),
        ..Default::default()
    };
    let line = preview_overscroll_line(&data, 120);
    let text = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert!(text.contains("Flash 2"), "{text}");
    assert!(text.contains("llmg-non-coding"), "{text}");
    assert!(!text.contains("deployments"), "{text}");
}
