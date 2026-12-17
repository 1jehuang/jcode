#[test]
fn legacy_prefix_evidence_is_agent_only_and_keeps_footer_width_bounded() {
    let body = "KV cache miss [low read] [prefix unchanged] turn 2 call 3: 4.35K cached / 20K expected tokens: ~15.6K tokens resent (cause unconfirmed).";
    assert_eq!(
        super::kv_cache_footer_summary(body).as_deref(),
        Some("15.6K KV cache miss · low read · agent prefix matched · 22% hit")
    );
    let message = super::DisplayMessage::system(format!("ℹ️ {body}"));
    for width in [0_u16, 1, 2, 3, 12, 30, 80, 120] {
        let lines = super::render_kv_cache_footer(&message, width).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].width() <= usize::from(width));
        if width >= 80 {
            assert!(lines[0].to_string().contains("agent prefix matched"));
        }
    }
    let mixed = "KV cache miss [low read] [prefix unchanged] [WS reused] turn 2: ~15K tokens resent (mentions [wire prefix matched]).";
    assert_eq!(
        super::kv_cache_footer_summary(mixed).as_deref(),
        Some("15K KV cache miss · WS reused · low read · agent prefix matched")
    );
    let unrelated =
        "KV cache miss [low read] turn 2: ~15K tokens resent (detail mentions [prefix unchanged]).";
    assert_eq!(
        super::kv_cache_footer_summary(unrelated).as_deref(),
        Some("15K KV cache miss · low read")
    );
}

#[test]
fn reuse_and_hit_rate_stay_visible_before_long_evidence_on_narrow_terminals() {
    let message = super::DisplayMessage::system(
        "ℹ️ KV cache miss [low read] [wire prefix matched] [WS reused] turn 2 call 3: 4K cached / 20K expected tokens: ~16K tokens resent (cause unconfirmed).",
    );
    for width in 0..=120 {
        let lines = super::render_kv_cache_footer(&message, width).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].width() <= usize::from(width));
        let text = lines[0].to_string();
        if width >= 32 {
            assert!(text.contains("WS reused"), "{width}: {text}");
        }
        if width >= 42 {
            assert!(text.contains("20% hit"), "{width}: {text}");
        }
        if width == 42 {
            assert!(text.ends_with('…'));
        }
        if width == 80 {
            assert_eq!(
                text,
                "╰ 16K KV cache miss · WS reused · 20% hit · low read · wire prefix matched"
            );
            assert_eq!(lines[0].spans[1].style.fg, Some(super::warning_color()));
            assert_eq!(lines[0].spans[2].style.fg, Some(super::dim_color()));
        }
    }
}

#[test]
fn wire_change_replaces_only_the_corresponding_generic_reason() {
    for (reason, evidence) in [
        ("harness: prefix changed", "wire prefix changed #4"),
        ("prefix_changed", "wire prefix changed #41"),
        ("prefix_changed", "wire prefix changed"),
        ("harness: system changed", "wire system changed"),
        ("tools_changed", "wire tools changed"),
    ] {
        let message = super::DisplayMessage::system(format!(
            "⚠️ KV cache miss [{reason}] [{evidence}] [WS reset (retry) → new] turn 2: 4K cached / 20K expected tokens: ~16K tokens resent"
        ));
        let lines = super::render_kv_cache_footer(&message, 80).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].to_string(),
            format!("╰ 16K KV cache miss · WS reset (retry) → new · 20% hit · {evidence}")
        );
    }
    let body = "KV cache miss [model switch] [wire prefix changed #4] [WS reset → new]: ~16K tokens resent";
    assert_eq!(
        super::kv_cache_footer_summary(body).unwrap(),
        "16K KV cache miss · WS reset → new · model switch · wire prefix changed #4"
    );
}

#[test]
fn socket_evidence_does_not_imply_a_known_prefix() {
    for socket in [
        "WS",
        "WS new",
        "WS reused",
        "HTTPS/SSE",
        "HTTPS",
        "WS reset → new",
        "WS reset → HTTPS/SSE",
        "WS reset (health) → HTTPS/SSE",
    ] {
        let body = format!("KV cache miss [unknown] [{socket}]: ~16K tokens resent");
        assert_eq!(
            super::kv_cache_footer_summary(&body).unwrap(),
            format!("16K KV cache miss · {socket} · unknown")
        );
    }
    let body = "KV cache miss [zero read] [agent prefix matched]: 0 cached / 16K expected tokens: ~16K tokens resent";
    assert_eq!(
        super::kv_cache_footer_summary(body).unwrap(),
        "16K KV cache miss · zero read · agent prefix matched · 0% hit"
    );
}

#[test]
fn ignores_unrelated_or_malformed_tags_and_their_fake_usage() {
    for extra in [
        "turn 2 [wire prefix matched] [WS reused]",
        "[wire prefix changed #4extra] [WS reused later]",
        "[wire prefix changed #-1] [WS reset (private data) → new]",
        "[wire prefix changed #] [WS reset (health) → arbitrary]",
        "[wire prefix changed #4\nsecret] [WS reset (retry\x1b) → new]",
        "[wire prefix changed #123456789012345678901] [unknown]",
        "[WS reset (~1 tokens 0 cached / 1 expected) → new]",
    ] {
        let message = super::DisplayMessage::system(format!(
            "KV cache miss [low read] {extra}: 4K cached / 20K expected tokens: ~16K tokens resent (mentions [wire prefix matched] [WS new])."
        ));
        let lines = super::render_kv_cache_footer(&message, 120).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].to_string(),
            "╰ 16K KV cache miss · low read · 20% hit",
            "{extra:?}"
        );
        assert_eq!(lines[0].spans[1].style.fg, Some(super::warning_color()));
    }
    assert!(
        super::kv_cache_footer_summary("KV cache miss turn 2 (mentions [WS reused])").is_none()
    );
}

#[test]
fn cache_miss_footer_colors_only_the_label_by_absolute_token_loss() {
    for (amount, expected) in [
        ("0", super::dim_color()),
        ("4.2K", super::dim_color()),
        ("9,999", super::dim_color()),
        ("10K", super::warning_color()),
        ("20.4k", super::warning_color()),
        ("49,999", super::warning_color()),
        ("50K", super::error_color()),
        ("86.1K", super::error_color()),
        ("1.2M", super::error_color()),
        ("unknown", super::warning_color()),
        ("NaN", super::warning_color()),
        ("inf", super::warning_color()),
        ("-1", super::warning_color()),
    ] {
        // Hit percentage is intentionally identical across severities.
        let message = super::DisplayMessage::system(format!(
            "ℹ️ KV cache miss [low read] [prefix unchanged]: 4K cached / 20K expected tokens: ~{amount} tokens resent"
        ));
        let lines = super::render_kv_cache_footer(&message, 160).unwrap();
        assert_eq!(lines[0].spans[0].style.fg, Some(super::dim_color()));
        assert_eq!(lines[0].spans[1].style.fg, Some(expected), "{amount}");
        assert_eq!(lines[0].spans[1].content, format!("{amount} KV cache miss"));
        assert_eq!(lines[0].spans[2].style.fg, Some(super::dim_color()));
        assert_eq!(
            lines[0].spans[2].content,
            " · low read · agent prefix matched · 20% hit"
        );
        for width in 0..=100 {
            let clipped = super::render_kv_cache_footer(&message, width).unwrap();
            assert_eq!(clipped.len(), 1);
            assert!(
                clipped[0].width() <= usize::from(width),
                "{amount}, {width}"
            );
        }
    }
}

#[test]
fn missing_amount_stays_amber_and_refreshes_are_not_loss_severity() {
    for body in [
        "KV cache miss [low read]: provider reported no cache read",
        "KV cache miss without structured evidence",
    ] {
        let message = super::DisplayMessage::system(body);
        let lines = super::render_kv_cache_footer(&message, 120).unwrap();
        assert_eq!(lines[0].spans[1].style.fg, Some(super::warning_color()));
    }
    for (icon, color) in [("ℹ️ ", super::dim_color()), ("⚠️ ", super::warning_color())] {
        let message = super::DisplayMessage::system(format!(
            "{icon}KV cache refresh [compaction]: ~100K tokens resent"
        ));
        let lines = super::render_kv_cache_footer(&message, 120).unwrap();
        assert_eq!(lines[0].spans[1].style.fg, Some(color));
        assert_eq!(lines[0].spans[2].style.fg, Some(super::dim_color()));
    }
}

#[test]
fn only_system_cache_notices_attach() {
    let body = "KV cache miss [low read]: ~4K tokens resent";
    let message = super::DisplayMessage::system(format!("ℹ️ {body}"));
    assert!(!super::needs_message_separator(&message));
    let lines = super::render_kv_cache_footer(&message, 80).unwrap();
    assert_eq!(lines[0].spans[1].style.fg, Some(super::dim_color()));
    let assistant = super::DisplayMessage::assistant(body);
    assert!(super::needs_message_separator(&assistant));
    assert!(super::render_kv_cache_footer(&assistant, 80).is_none());
    assert!(super::needs_message_separator(
        &super::DisplayMessage::system("ordinary notice")
    ));
    let refresh = super::DisplayMessage::system("KV cache refresh [compaction]: ~4K tokens resent");
    assert!(!super::needs_message_separator(&refresh));
    assert_eq!(
        super::render_kv_cache_footer(&refresh, 80).unwrap()[0].spans[1]
            .style
            .fg,
        Some(super::dim_color())
    );
}

#[test]
fn summarizes_miss_reason_missed_and_hit_pct() {
    let s = super::kv_cache_footer_summary(
        "KV cache miss [provider switch] turn 3 call 2: 28.6K cached / 47.6K expected tokens: ~19.0K tokens resent (x). See KV_CACHE_USAGE in logs.",
    );
    assert_eq!(
        s.as_deref(),
        Some("19.0K KV cache miss · provider switch · 60% hit")
    );
}
