//! Post-crossterm fixtures for native Windows INPUT_RECORD color replies.
//!
//! Evidence: crossterm 0.29.0 src/event/sys/windows/parse.rs, lines 79-97,
//! 242-279 and 285-291. Printable u_char records become ordinary Char events,
//! modifiers come from ControlKeyState, and key_down determines Press/Release.
//! Unlike the Unix reader, Windows does not combine ESC + ']' into Alt+']'.
//! With virtual_key_code=0, ESC and BEL take get_char_for_key/ToUnicodeEx(0)
//! and can disappear entirely. A realistic OSC reply therefore arrives as
//! plain "]11;rgb:...\\". BEL-terminated replies may have no observable
//! terminator at all.

use super::*;
use crossterm::event::{KeyEvent, KeyEventState};

fn record(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
    Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))
}

fn character(ch: char, modifiers: KeyModifiers) -> Event {
    record(KeyCode::Char(ch), modifiers, KeyEventKind::Press)
}

fn expecting(now: Instant) -> ColorReports {
    ColorReports {
        expecting_until: Some(now + REPORT_TIMEOUT),
        ..ColorReports::default()
    }
}

fn text(value: &str) -> Vec<Event> {
    value
        .chars()
        .map(|ch| character(ch, KeyModifiers::NONE))
        .collect()
}

fn explicit_terminators() -> [(&'static str, Vec<Event>); 3] {
    [
        ("BEL", vec![character('g', KeyModifiers::CONTROL)]),
        (
            "ST",
            vec![
                record(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
                character('\\', KeyModifiers::NONE),
            ],
        ),
        ("native ST", text("\\")),
    ]
}

fn feed(filter: &mut ColorReports, events: &[Event], now: Instant) {
    for event in events {
        filter.push(event.clone(), now);
    }
}

fn output(filter: &mut ColorReports) -> Vec<Event> {
    filter.ready.drain(..).collect()
}

#[test]
fn windows_native_records_consume_rgb_and_rgba_without_slashes() {
    let now = Instant::now();
    for (body, mode) in [
        ("11;rgb:ffff/ffff/ffff", ThemeMode::Light),
        ("11;rgb:0000/0000/0000", ThemeMode::Dark),
        ("11;rgba:ffff/ffff/ffff/0000", ThemeMode::Light),
    ] {
        let mut filter = expecting(now);
        let events = text(&format!("]{body}\\"));
        for (index, event) in events.iter().enumerate() {
            filter.push(event.clone(), now + Duration::from_millis(index as u64));
            assert!(
                filter.ready.is_empty(),
                "leaked native record {index}: {event:?}"
            );
        }
        assert_eq!(filter.mode, Some(mode), "{body}");
        assert!(filter.expecting_until.is_none());
        assert!(filter.deadline().is_none());
    }
}

#[test]
fn windows_fragmented_native_report_preserves_surrounding_slash_commands() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let before = text("herdr /help \\");
    feed(&mut filter, &before, now);
    assert_eq!(output(&mut filter), before);
    feed(&mut filter, &text("]11;rgb:"), now);
    feed(
        &mut filter,
        &text("ffff/ffff/"),
        now + Duration::from_millis(100),
    );
    assert!(filter.ready.is_empty());
    assert_eq!(filter.mode, None);
    feed(
        &mut filter,
        &text("ffff\\"),
        now + Duration::from_millis(200),
    );
    assert!(
        filter.ready.is_empty(),
        "fragmented OSC body leaked into composer"
    );
    assert_eq!(filter.mode, Some(ThemeMode::Light));
    let after = text("/model \\");
    feed(&mut filter, &after, now + Duration::from_millis(210));
    assert_eq!(output(&mut filter), after);
}

#[test]
fn windows_query_does_not_eat_typing_slash_commands_or_pastes() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let mut events = text("herdr /help /model C:\\src\\jcode ]hello 123");
    events.push(Event::Paste("\x1b]11;rgb:ff/ff/ff\x1b\\ /help".into()));
    feed(&mut filter, &events, now);
    // A briefly held native introducer must not change subsequent typing.
    filter.expire(now + PREFIX_TIMEOUT);
    assert_eq!(output(&mut filter), events);
    assert_eq!(filter.mode, None);
}

#[test]
fn windows_genuine_modifiers_and_key_kinds_are_preserved_exactly() {
    let now = Instant::now();
    for pending_query in [false, true] {
        let mut filter = if pending_query {
            expecting(now)
        } else {
            ColorReports::default()
        };
        let mut events = vec![
            character('/', KeyModifiers::ALT),
            character('x', KeyModifiers::ALT),
            character('r', KeyModifiers::CONTROL),
            character('?', KeyModifiers::SHIFT),
            character('e', KeyModifiers::ALT | KeyModifiers::CONTROL),
            character(']', KeyModifiers::ALT | KeyModifiers::SHIFT),
            record(KeyCode::Char('/'), KeyModifiers::NONE, KeyEventKind::Repeat),
            record(
                KeyCode::Char('/'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ),
            record(KeyCode::Left, KeyModifiers::CONTROL, KeyEventKind::Press),
        ];
        events.push(Event::Key(KeyEvent::new_with_kind_and_state(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
            KeyEventState::CAPS_LOCK,
        )));
        feed(&mut filter, &events, now);
        assert_eq!(output(&mut filter), events, "pending_query={pending_query}");
        assert_eq!(filter.mode, None);
    }
}

#[test]
fn windows_report_like_typing_outside_query_is_preserved() {
    let now = Instant::now();
    let mut filter = ColorReports::default();
    let events = text("]11;rgb:ffff/ffff/ffff\\ 11;rgb:00/00/00\\ /help");
    feed(&mut filter, &events, now);
    assert_eq!(output(&mut filter), events);
    assert_eq!(filter.mode, None);
}

#[test]
fn windows_nonreport_bracket_prefix_replays_as_soon_as_it_mismatches() {
    let now = Instant::now();
    for suffix in [
        character('h', KeyModifiers::NONE),
        character('x', KeyModifiers::ALT),
        character('r', KeyModifiers::CONTROL),
        record(KeyCode::Left, KeyModifiers::NONE, KeyEventKind::Press),
    ] {
        let mut filter = expecting(now);
        let bracket = character(']', KeyModifiers::NONE);
        filter.push(bracket.clone(), now);
        assert!(filter.ready.is_empty());
        filter.push(suffix.clone(), now + Duration::from_millis(1));
        assert_eq!(output(&mut filter), vec![bracket, suffix]);
        assert_eq!(filter.mode, None);
        assert!(filter.deadline().is_none());
    }
}

#[test]
fn windows_incomplete_introducer_timeout_replays_then_slash_command_survives() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let prefix = text("]1");
    feed(&mut filter, &prefix, now);
    assert!(filter.ready.is_empty());
    filter.expire(now + PREFIX_TIMEOUT);
    assert_eq!(output(&mut filter), prefix);
    let command = text("/help");
    feed(&mut filter, &command, now + PREFIX_TIMEOUT);
    assert_eq!(output(&mut filter), command);
    assert_eq!(filter.mode, None);
}

#[test]
fn windows_missing_bel_and_truncated_body_timeout_drop_noise_and_recover() {
    let now = Instant::now();
    for body in ["]11;rgb:ff/", "]11;rgb:ffff/ffff/ffff"] {
        let mut filter = expecting(now);
        // Both a truncated ST reply and a complete BEL reply whose BEL was
        // discarded by ToUnicodeEx must never be replayed as user input.
        feed(&mut filter, &text(body), now);
        filter.expire(now + REPORT_TIMEOUT);
        assert!(filter.ready.is_empty(), "partial report replayed: {body}");
        let command = text("/model");
        feed(&mut filter, &command, now + REPORT_TIMEOUT);
        assert_eq!(output(&mut filter), command);

        // A later query/reply must work after that timeout as well.
        filter.expecting_until = Some(now + REPORT_TIMEOUT * 3);
        feed(
            &mut filter,
            &text("]11;rgb:00/00/00\\"),
            now + REPORT_TIMEOUT,
        );
        assert!(filter.ready.is_empty());
        assert_eq!(filter.mode, Some(ThemeMode::Dark));
    }
}

#[test]
fn windows_missing_bel_preserves_immediate_typing_after_complete_report() {
    let now = Instant::now();
    let mut filter = expecting(now);
    feed(&mut filter, &text("]11;rgb:ffff/ffff/ffff"), now);
    assert!(filter.ready.is_empty());
    let command = text("/model C:\\src\\project");
    feed(&mut filter, &command, now + Duration::from_millis(1));
    assert_eq!(output(&mut filter), command);
    filter.expire(now + REPORT_TIMEOUT);
    assert!(
        filter.ready.is_empty(),
        "late expiry replayed query reply bytes"
    );
}

#[test]
fn windows_partial_report_releases_first_invalid_color_character_immediately() {
    let now = Instant::now();
    let mut filter = expecting(now);
    feed(&mut filter, &text("]11;rgb:ff/"), now);
    assert!(filter.ready.is_empty());
    let typing = text("hello /model C:\\src\\jcode");
    feed(&mut filter, &typing, now + Duration::from_millis(1));
    assert_eq!(output(&mut filter), typing);
    filter.expire(now + REPORT_TIMEOUT);
    assert!(filter.ready.is_empty());
}

#[test]
fn windows_missing_bel_preserves_hex_leading_typing_for_all_channel_widths() {
    let now = Instant::now();
    for width in 1..=4 {
        for channels in [3, 4] {
            let component = "f".repeat(width);
            let space = if channels == 3 { "rgb" } else { "rgba" };
            let body = format!("]11;{space}:{}", vec![component; channels].join("/"));
            for suffix in ["explain", "cafe", "abcdef", "ABCDEF"] {
                // Exercise both contiguous input and a new batch arriving before
                // any timeout. A missing BEL is not an invitation to eat hex text.
                for fragmented in [false, true] {
                    let mut filter = expecting(now);
                    if fragmented {
                        for ch in body.chars() {
                            feed(&mut filter, &text(&ch.to_string()), now);
                            assert!(filter.ready.is_empty(), "{body}");
                        }
                        for ch in suffix.chars() {
                            feed(
                                &mut filter,
                                &text(&ch.to_string()),
                                now + Duration::from_millis(1),
                            );
                        }
                    } else {
                        feed(&mut filter, &text(&format!("{body}{suffix}")), now);
                    }
                    // All-hex typing is indistinguishable from a wider final
                    // component until a terminator, invalid character or timeout.
                    if suffix.chars().all(|ch| ch.is_ascii_hexdigit()) {
                        filter.expire(now + REPORT_TIMEOUT);
                    }
                    assert_eq!(
                        output(&mut filter),
                        text(suffix),
                        "{body}, suffix={suffix}, fragmented={fragmented}"
                    );
                    assert_eq!(filter.mode, Some(ThemeMode::Light), "{body}");
                    filter.expire(now + REPORT_TIMEOUT);
                    assert!(filter.ready.is_empty(), "late replay: {body}");
                }
            }
        }
    }
}

#[test]
fn windows_explicit_terminators_preserve_hex_leading_typing_for_all_widths() {
    let now = Instant::now();
    for width in 1..=4 {
        for channels in [3, 4] {
            let component = "f".repeat(width);
            let space = if channels == 3 { "rgb" } else { "rgba" };
            let body = format!("]11;{space}:{}", vec![component; channels].join("/"));
            for (terminator, terminator_events) in explicit_terminators() {
                let mut filter = expecting(now);
                for event in text(&body).into_iter().chain(terminator_events) {
                    filter.push(event, now);
                    assert!(filter.ready.is_empty(), "{body}, {terminator:?}");
                }
                let suffix = text("explain cafe abcdef ABCDEF");
                feed(&mut filter, &suffix, now + Duration::from_millis(1));
                assert_eq!(output(&mut filter), suffix, "{body}, {terminator:?}");
                assert_eq!(filter.mode, Some(ThemeMode::Light), "{body}");
            }
        }
    }
}

#[test]
fn windows_expired_query_does_not_capture_literal_report_or_backslash() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let events = text("]11;rgb:ff/ff/ff\\ /help \\");
    feed(&mut filter, &events, now + REPORT_TIMEOUT);
    filter.expire(now + REPORT_TIMEOUT + PREFIX_TIMEOUT);
    assert_eq!(output(&mut filter), events);
    assert_eq!(filter.mode, None);
}

#[test]
fn windows_explicit_terminators_preserve_mixed_channel_widths() {
    let now = Instant::now();
    // Components independently permit 1-4 hex digits. A native missing-BEL
    // heuristic must not redefine the grammar of explicitly terminated replies.
    for body in [
        "]11;rgb:f/ff/fff",
        "]11;rgb:ff/ff/ffff",
        "]11;rgb:ffff/fff/f",
        "]11;rgba:f/ff/fff/ffff",
        "]11;rgba:ff/ff/ff/ffff",
        "]11;rgba:ffff/fff/ff/f",
    ] {
        for (terminator, terminator_events) in explicit_terminators() {
            let mut filter = expecting(now);
            for event in text(body).into_iter().chain(terminator_events) {
                filter.push(event, now);
                assert!(filter.ready.is_empty(), "{body}, {terminator:?}");
            }
            let suffix = text("explain cafe abcdef ABCDEF");
            feed(&mut filter, &suffix, now + Duration::from_millis(1));
            assert_eq!(output(&mut filter), suffix, "{body}, {terminator:?}");
            assert_eq!(filter.mode, Some(ThemeMode::Light), "{body}");
        }
    }
}

fn ambiguous_hex_tail() -> Vec<Event> {
    vec![
        character('A', KeyModifiers::SHIFT),
        Event::Key(KeyEvent::new_with_kind_and_state(
            KeyCode::Char('B'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
            KeyEventState::CAPS_LOCK,
        )),
    ]
}

#[test]
fn windows_missing_bel_replays_exact_hex_events_before_input_boundaries() {
    let now = Instant::now();
    for body in ["]11;rgb:ff/ff/ff", "]11;rgba:ff/ff/ff/ff"] {
        for boundary in [
            Event::Paste("cafe /model".into()),
            character('r', KeyModifiers::CONTROL),
            record(KeyCode::Left, KeyModifiers::NONE, KeyEventKind::Repeat),
        ] {
            let mut filter = expecting(now);
            let mut expected = ambiguous_hex_tail();
            feed(&mut filter, &text(body), now);
            feed(&mut filter, &expected, now);
            assert!(filter.ready.is_empty());
            filter.push(boundary.clone(), now + Duration::from_millis(1));
            expected.push(boundary);
            assert_eq!(output(&mut filter), expected, "{body}");
            assert_eq!(filter.mode, Some(ThemeMode::Light));
            filter.expire(now + REPORT_TIMEOUT);
            assert!(filter.ready.is_empty());
        }
    }
}

#[test]
fn windows_missing_bel_replays_hex_tail_before_split_escape_mismatch() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let mut expected = ambiguous_hex_tail();
    feed(&mut filter, &text("]11;rgb:ff/ff/ff"), now);
    feed(&mut filter, &expected, now);
    let escape = record(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    filter.push(escape.clone(), now + Duration::from_millis(1));
    assert!(filter.ready.is_empty());
    let mismatch = character('x', KeyModifiers::NONE);
    filter.push(mismatch.clone(), now + Duration::from_millis(2));
    expected.extend([escape, mismatch]);
    assert_eq!(output(&mut filter), expected);
    assert_eq!(filter.mode, Some(ThemeMode::Light));
    assert!(filter.deadline().is_none());
}

#[test]
fn windows_missing_bel_split_escape_timeout_replays_only_hex_tail() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let expected = ambiguous_hex_tail();
    feed(&mut filter, &text("]11;rgba:ff/ff/ff/ff"), now);
    feed(&mut filter, &expected, now);
    filter.push(
        record(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press),
        now + Duration::from_millis(1),
    );
    assert!(filter.ready.is_empty());
    // A held ESC may be a partial ST terminator, not a trailing hex key.
    filter.expire(now + REPORT_TIMEOUT);
    assert_eq!(output(&mut filter), expected);
    assert_eq!(filter.mode, Some(ThemeMode::Light));
    assert!(filter.deadline().is_none());
    let command = text("/help");
    feed(&mut filter, &command, now + REPORT_TIMEOUT);
    assert_eq!(output(&mut filter), command);
}

#[test]
fn windows_new_report_replays_prior_hex_tail_and_still_parses_reply() {
    let now = Instant::now();
    let mut filter = expecting(now);
    let expected = ambiguous_hex_tail();
    feed(&mut filter, &text("]11;rgb:ff/ff/ff"), now);
    feed(&mut filter, &expected, now);
    assert!(filter.ready.is_empty());
    filter.push(
        character(']', KeyModifiers::ALT),
        now + Duration::from_millis(1),
    );
    assert_eq!(output(&mut filter), expected);
    assert_eq!(filter.mode, Some(ThemeMode::Light));
    feed(
        &mut filter,
        &text("11;rgb:00/00/00\\"),
        now + Duration::from_millis(2),
    );
    assert!(filter.ready.is_empty());
    assert_eq!(filter.mode, Some(ThemeMode::Dark));
    assert!(filter.deadline().is_none());
}
