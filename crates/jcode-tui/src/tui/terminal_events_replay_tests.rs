mod replay {
    #[test]
    fn second_split_escape_tap_after_expiry_still_presses() {
        let _lock = guard_test_lock();
        // A release-only tap never arms the latch, so a second tap must
        // press again. (4837006853)
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let tap = |g: &mut CsiTailGuard| feed_guard_split_tail(g, escape(), b"[27;1:3u", now);
        assert_eq!(tap(&mut guard), vec![escape()]);
        assert!(!guard.esc_press_out, "release-only taps never arm the latch");
        let second = tap(&mut guard);
        assert_eq!(second, vec![escape()], "second tap must not be swallowed");
    }

    use super::super::super::KITTY_KEYBOARD_PUSH_ACTIVE;
    use super::*;

    #[test]
    fn typing_right_after_a_completed_report_is_replayed() {
        let _lock = guard_test_lock();
        // `2x` queued behind a burst: the digit alone is not a report
        // continuation (a second report starts with its own `[`), and the
        // final `x` is not a report final, so both characters must reach
        // the app instead of being swallowed with the report.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[O", now);
        assert_eq!(delivered, vec![Event::FocusLost]);
        KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let outcome = guard.push(press('2'), now + Duration::from_millis(3));
        assert!(matches!(outcome, GuardOutcome::Held));
        let outcome = guard.push(press('x'), now + Duration::from_millis(4));
        KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            other => panic!("expected pass, got {other:?}"),
        };
        assert_eq!(delivered, vec![press('2'), press('x')]);
    }

    #[test]
    fn headless_tail_without_separator_replays_typing() {
        let _lock = guard_test_lock();
        // Fast `1M` after a report matches the grammar but lacks a separator.
        // It must replay, unlike a headless mouse tail such as `35;49;28M`.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let mut delivered = feed_guard_split_tail(&mut guard, escape(), b"[O", now);
        assert_eq!(delivered, vec![Event::FocusLost]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
        KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let mut at = now + Duration::from_millis(3);
        assert!(matches!(guard.push(press('1'), at), GuardOutcome::Held));
        at += Duration::from_millis(1);
        let outcome = guard.push(press('M'), at);
        KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        match outcome {
            GuardOutcome::Pass(events) => delivered.extend(events),
            other => panic!("expected typing to replay, got {other:?}"),
        }
        assert_eq!(delivered, vec![Event::FocusLost, press('1'), press('M')]);
    }

    #[test]
    fn split_high_unicode_press_report_reaches_the_composer() {
        let _lock = guard_test_lock();
        // Split Alt+fullwidth-Ａ (`[65313;3u`): U+FF21 is above the
        // functional private-use range, so it is real text, not a drop.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[65313;3u", now);
        assert_eq!(
            delivered,
            vec![Event::Key(KeyEvent::new(KeyCode::Char('\u{ff21}'), KeyModifiers::ALT))]
        );
    }
}
