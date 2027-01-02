use super::strip_terminal_control_sequences;
use super::{
    OSC_ST_GRACE, PENDING_OSC_ST, clear_pending_osc_st, note_pending_osc_st,
    takes_pending_osc_st_terminator,
};
use std::time::{Duration, Instant};

/// Remnants of terminal reports must never reach the composer (#540).
#[test]
fn strips_escape_and_bare_report_remnants() {
    for (input, expected) in [
        // Full mouse report, and the bare tail left by a torn read.
        ("\x1b[<65;50;24M", ""),
        ("[<65;50;24M", ""),
        ("hi[<65;50;24Mthere", "hithere"),
        ("[<65;50;24m", ""),
        // Bracketed paste markers and cursor/focus reports.
        ("[200~", ""),
        ("[201~", ""),
        ("[12;40R", ""),
        ("[1I", ""),
        ("[1O", ""),
        // 8-bit CSI introducer.
        ("\u{9b}[<65;50;24M", ""),
        // Stray C0 controls, but tabs and newlines survive.
        ("a\x07b", "ab"),
        ("a\tb\nc", "a\tb\nc"),
        // Truncated escape with no final byte: drop the remnant.
        ("\x1b[<65;5", ""),
    ] {
        assert_eq!(
            strip_terminal_control_sequences(input),
            expected,
            "input {input:?} should sanitize to {expected:?}"
        );
    }
}

/// The guard must not eat text a user actually typed. Being too aggressive
/// here is worse than missing a remnant.
#[test]
fn preserves_ordinary_bracketed_text() {
    for input in [
        "array[0]",
        "list[1] = list[2]",
        "[TODO] fix this",
        "see docs[1] and notes[2]",
        "fn f(v: Vec<u8>) -> [u8; 4]",
        "a[b]c",
        "[]",
        "[",
        "]",
        "[abc]",
        "[1]",
        "[12;40]",
        "plain text with no brackets",
        "emoji 🎉 and accents café",
        "match x { [a, b] => a + b }",
    ] {
        assert_eq!(
            strip_terminal_control_sequences(input),
            input,
            "input {input:?} must be preserved verbatim"
        );
    }
}

/// Late OSC 11 replies typed into the composer key by key (#970).
#[test]
fn strips_late_osc_color_replies() {
    use super::strip_osc_color_replies;
    let strip = |input: &str| {
        strip_osc_color_replies(input, input.len()).map(|(text, cursor)| {
            assert_eq!(cursor, text.len(), "cursor must stay at the end");
            text
        })
    };
    assert_eq!(strip("11;rgb:3030/3434/4646").as_deref(), Some(""));
    assert_eq!(strip("hi11;rgb:3030/3434/4646").as_deref(), Some("hi"));
    assert_eq!(strip("]11;rgb:30/34/46\\hello").as_deref(), Some("hello"));
    assert_eq!(
        strip("10;rgb:cdcd/d6d6/f4f411;rgb:0000/0000/0000").as_deref(),
        Some("")
    );
    assert_eq!(strip("11;rgba:ffff/ffff/ffff/ffff").as_deref(), Some(""));

    // Half-arrived replies are left alone until the last component is
    // complete, so no tail is stranded.
    for partial in ["11;rgb:", "11;rgb:3030/34", "11;rgb:3030/3434/46"] {
        assert_eq!(strip(partial), None, "{partial:?}");
    }
    // Ordinary text survives.
    for text in ["rgb:3030/3434/4646", "111;rgb:30/34/46", "use rgb(1,2,3)"] {
        assert_eq!(strip(text), None, "{text:?}");
    }

    // A cursor in the middle of the draft is remapped across the removal.
    let input = "ab11;rgb:30/34/46cd";
    assert_eq!(
        strip_osc_color_replies(input, input.len() - 2),
        Some(("abcd".to_string(), 2))
    );
}

/// An ST-terminated reply leaves its trailing `\` as a later, separate
/// insertion on terminals such as WezTerm (#2767). The scrubber must drop it
/// instead of letting it accumulate in the draft on every theme poll.
#[test]
fn strips_st_terminator_from_a_later_insertion() {
    use super::strip_osc_color_replies;

    // Clear state left by other tests sharing this worker thread.
    assert_eq!(strip_osc_color_replies("", 0), None);
    clear_pending_osc_st();

    let body = "11;rgb:3030/3434/4646";
    assert_eq!(
        strip_osc_color_replies(body, body.len()),
        Some((String::new(), 0))
    );
    // A lone backslash arriving next is the terminator, not text.
    assert!(takes_pending_osc_st_terminator("\\"));

    // A backslash typed long after the reply is ordinary text again.
    assert!(!takes_pending_osc_st_terminator("\\"));
}

/// The terminator is judged on the text being inserted, so a draft that
/// already holds text still drops it (#2767).
#[test]
fn strips_st_terminator_with_text_already_in_the_draft() {
    use super::strip_osc_color_replies;

    let input = "hi11;rgb:3030/3434/4646";
    assert_eq!(
        strip_osc_color_replies(input, input.len()),
        Some(("hi".to_string(), 2))
    );
    assert!(takes_pending_osc_st_terminator("\\"));
}

/// A reply that already carried its `\` in the same insertion must not arm
/// the marker, or the user's next typed backslash would disappear (#2767).
#[test]
fn reply_that_already_has_its_terminator_does_not_arm_the_marker() {
    use super::strip_osc_color_replies;

    let pasted = "]11;rgb:30/34/46\\";
    assert_eq!(
        strip_osc_color_replies(pasted, pasted.len()),
        Some((String::new(), 0))
    );
    assert!(!takes_pending_osc_st_terminator("\\"));
}

/// A marker older than the grace window, or cleared by another insertion,
/// must leave a typed backslash alone (#2767).
#[test]
fn pending_st_marker_expires_after_the_grace_window() {
    PENDING_OSC_ST.with(|cell| {
        cell.set(Some(
            Instant::now() - OSC_ST_GRACE - Duration::from_millis(1),
        ))
    });
    assert!(!takes_pending_osc_st_terminator("\\"));

    note_pending_osc_st();
    assert!(!takes_pending_osc_st_terminator("a"));
    assert!(!takes_pending_osc_st_terminator("\\"));
}

/// Non-suspicious text must not be reallocated.
#[test]
fn borrows_when_nothing_to_strip() {
    assert!(matches!(
        strip_terminal_control_sequences("array[0] = 1"),
        std::borrow::Cow::Borrowed(_)
    ));
}
