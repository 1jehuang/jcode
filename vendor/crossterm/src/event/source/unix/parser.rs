//! Byte buffering shared by both Unix readers.
//!
//! A short TTY read is not an event boundary. In particular, Ghostty can split
//! a mouse or kitty keyboard report immediately after ESC. Keep that byte for
//! a bounded ambiguity window instead of clearing the composer's input.

use crate::event::{sys::unix::parse::parse_event, InternalEvent};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const ESCAPE_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub(super) struct Parser {
    buffer: Vec<u8>,
    internal_events: VecDeque<InternalEvent>,
    escape_since: Option<Instant>,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            buffer: Vec::with_capacity(256),
            internal_events: VecDeque::with_capacity(128),
            escape_since: None,
        }
    }
}

impl Parser {
    pub(super) fn advance(&mut self, bytes: &[u8], _more: bool) {
        self.advance_at(bytes, Instant::now());
    }

    fn advance_at(&mut self, bytes: &[u8], now: Instant) {
        // Process available continuation bytes before checking the clock: a
        // busy renderer must not turn an already-readable report into Escape.
        for byte in bytes {
            self.buffer.push(*byte);
            if self.buffer == [0x1b] {
                self.escape_since = Some(now);
                continue;
            }
            self.escape_since = None;
            match parse_event(&self.buffer, true) {
                Ok(Some(event)) => {
                    self.internal_events.push_back(event);
                    self.buffer.clear();
                }
                Ok(None) => {}
                Err(_) => self.buffer.clear(),
            }
        }
    }

    /// Clamp a caller's wait without making poll(Duration::ZERO) blocking.
    pub(super) fn poll_timeout(&self, timeout: Option<Duration>) -> Option<Duration> {
        self.poll_timeout_at(timeout, Instant::now())
    }

    fn poll_timeout_at(&self, timeout: Option<Duration>, now: Instant) -> Option<Duration> {
        match self.escape_since {
            Some(since) => {
                let left = ESCAPE_TIMEOUT.saturating_sub(now.saturating_duration_since(since));
                Some(timeout.map_or(left, |timeout| timeout.min(left)))
            }
            None => timeout,
        }
    }

    pub(super) fn expire_escape(&mut self) {
        self.expire_escape_at(Instant::now());
    }

    fn expire_escape_at(&mut self, now: Instant) {
        if self.escape_since.map_or(false, |since| {
            now.saturating_duration_since(since) >= ESCAPE_TIMEOUT
        }) {
            if let Ok(Some(event)) = parse_event(&self.buffer, false) {
                self.internal_events.push_back(event);
            }
            self.buffer.clear();
            self.escape_since = None;
        }
    }
}

impl Iterator for Parser {
    type Item = InternalEvent;

    fn next(&mut self) -> Option<Self::Item> {
        self.internal_events.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
    };

    fn event(event: Event) -> InternalEvent {
        InternalEvent::Event(event)
    }

    #[test]
    fn mouse_and_kitty_reports_survive_every_read_boundary() {
        let cases: &[(&[u8], InternalEvent)] = &[
            (
                b"\x1b[<65;36;56M",
                event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 35,
                    row: 55,
                    modifiers: KeyModifiers::NONE,
                })),
            ),
            (
                b"\x1b[105;1:3u",
                event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('i'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                ))),
            ),
            (
                b"\x1b[A",
                event(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))),
            ),
            (
                b"\x1bx",
                event(Event::Key(KeyEvent::new(
                    KeyCode::Char('x'),
                    KeyModifiers::ALT,
                ))),
            ),
        ];
        let now = Instant::now();
        for (bytes, expected) in cases {
            for split in 1..bytes.len() {
                let mut parser = Parser::default();
                parser.advance_at(&bytes[..split], now);
                assert_eq!(parser.next(), None, "premature event at {split}: {bytes:?}");
                parser.advance_at(&bytes[split..], now + Duration::from_millis(10));
                assert_eq!(parser.next(), Some(expected.clone()));
                assert_eq!(parser.next(), None);
                parser.expire_escape_at(now + Duration::from_secs(1));
                assert_eq!(parser.next(), None, "stale Escape after report");
            }
        }
    }

    #[test]
    fn escape_is_delivered_once_after_bounded_wait() {
        let now = Instant::now();
        let mut parser = Parser::default();
        parser.advance_at(b"\x1b", now);
        assert_eq!(parser.next(), None);
        assert_eq!(parser.poll_timeout_at(None, now), Some(ESCAPE_TIMEOUT));
        assert_eq!(
            parser.poll_timeout_at(Some(Duration::ZERO), now),
            Some(Duration::ZERO)
        );
        parser.expire_escape_at(now + ESCAPE_TIMEOUT - Duration::from_millis(1));
        assert_eq!(parser.next(), None);
        parser.expire_escape_at(now + ESCAPE_TIMEOUT);
        assert_eq!(parser.next(), Some(event(Event::Key(KeyCode::Esc.into()))));
        parser.expire_escape_at(now + Duration::from_secs(1));
        assert_eq!(parser.next(), None);
        assert_eq!(parser.poll_timeout_at(None, now), None);
    }

    #[test]
    fn fragmented_reports_do_not_clear_a_long_draft() {
        let now = Instant::now();
        let mut parser = Parser::default();
        let draft = "a".repeat(1022);
        let mut input = draft.as_bytes().to_vec();
        input.push(0x1b);
        parser.advance_at(&input, now);
        let mut actual = String::new();
        for _ in 0..draft.len() {
            match parser.next() {
                Some(InternalEvent::Event(Event::Key(key))) => {
                    if let KeyCode::Char(ch) = key.code {
                        actual.push(ch);
                    } else {
                        panic!("unexpected key: {key:?}");
                    }
                }
                other => panic!("unexpected input: {other:?}"),
            }
        }
        assert_eq!(parser.next(), None);
        parser.advance_at(b"[<65;36;56M", now + Duration::from_millis(5));
        assert!(matches!(
            parser.next(),
            Some(InternalEvent::Event(Event::Mouse(_)))
        ));
        assert_eq!(actual, draft);
        assert_eq!(parser.next(), None);
    }

    #[test]
    #[cfg(feature = "bracketed-paste")]
    fn bytewise_paste_and_unicode_preserve_text() {
        let now = Instant::now();
        let mut parser = Parser::default();
        for byte in "\x1b[200~héllo\x1b[201~".as_bytes() {
            parser.advance_at(&[*byte], now);
        }
        assert_eq!(parser.next(), Some(event(Event::Paste("héllo".into()))));
        assert_eq!(parser.next(), None);
    }
}
