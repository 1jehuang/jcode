//! Guard for ESC-split terminal reports: see [`CsiTailGuard`].

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) const CSI_TAIL_HOLD_TIMEOUT: Duration = Duration::from_millis(50);
pub(super) const CSI_TAIL_INTER_BYTE: Duration = Duration::from_millis(50);
/// `REPORT_ALTERNATE_KEYS` appends up to three extra fields to a CSI u
/// report (`[1080:1048:98;3:3u` is 18 bytes), so the body buffer holds
/// the `[` introducer plus the longest decodable tail.
const CSI_TAIL_MAX_LEN: usize = 32;

/// Swallow keyboard/mouse/focus reports that arrive ESC-split from terminals
/// with a partial kitty-keyboard implementation (#2140): iTerm2 accepts the
/// kitty push but writes report byte-chunks separately, so a read can land
/// exactly after the `ESC` byte. Crossterm then emits a bare Escape press for
/// the head and every tail byte (`[98;1:3u`, `[O`) as an insertable character,
/// and the fragments land in the composer as garbage. Doubled escapes and
/// reports following a completed one leak the same way. Terminals that encode
/// a report in one write never split, so this guard stays dormant for them.
///
/// The guard runs only while jcode owns a kitty push, and only swallows
/// bursts that keep a 50ms inter-arrival pace: report fragments arrive in
/// one burst while human typing cannot sustain that cadence. After a bare
/// Escape press it holds the event briefly, awaiting a continuation:
///
/// * `[` at burst pace: the tail of a split CSI report (parameters
///   `0-9 ; : < ?`, then a final byte in `0x40..=0x7e`). Completion
///   reconstructs what the report carried: a key event from its press half,
///   `Esc` from the release of the escape that armed the watch, a focus
///   event from `[I`/`[O`, an SGR mouse event, or nothing for reply noise.
///   The held escape head is consumed with it.
/// * `]`: a split OSC reply head; the guard stands down for the report
///   reassembler.
/// * anything else, or the 50ms deadline: everything held is replayed
///   untouched in arrival order, so a human pressing Escape and typing
///   loses nothing. Terminals that report event types disarm the hold with
///   the burst-paced release report of the same keypress. A fresh Escape at
///   or after the deadline replays the expired hold and re-arms on the new
///   press: a slow double-tap costs one hold window of latency, never a
///   lost press. A burst delayed past the window likewise replays, adding
///   latency rather than a drop. `Post` drops headless reports like
///   `35;49;28M` only with `;` or `<`; bare-digit tails and incomplete
///   matches replay.
#[derive(Default)]
pub(super) struct CsiTailGuard {
    pub(super) held: Vec<Event>,
    body: Vec<u8>,
    started: Option<Instant>,
    last_at: Option<Instant>,
    pub(super) phase: CsiTailPhase,
    /// Whether a split Esc press was already delivered — either as a real
    /// press report (`[27u`) or as a held bare Escape the watch replayed after
    /// expiry — so its later release report (`[27;1:3u`) must not synthesize
    /// a second press. One physical keypress, one press event. Survives watch
    /// expiry; an intact release report clears it so the next keypress starts
    /// fresh. (4837006853)
    pub(super) esc_press_out: bool,
}

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
pub(super) enum CsiTailPhase {
    #[default]
    Idle,
    /// A bare Escape press is held, awaiting a burst-pace continuation.
    Armed,
    /// Report bytes are being matched against the grammar.
    Tail,
    /// A report just completed; a burst-paced follower is a headless report.
    Post,
}

/// What the guard decided about one raw event.
#[derive(Debug)]
pub(super) enum GuardOutcome {
    /// Deliver these events to the app, in arrival order.
    Pass(Vec<Event>),
    /// Report noise consumed silently.
    Drop,
    /// Event held; nothing to deliver yet.
    Held,
}

impl CsiTailGuard {
    fn enabled(&self) -> bool {
        crate::tui::KITTY_KEYBOARD_PUSH_ACTIVE.load(Ordering::Relaxed)
    }

    fn disarm(&mut self) {
        self.started = None;
        self.last_at = None;
        self.phase = CsiTailPhase::Idle;
        self.body.clear();
    }

    fn replay(&mut self) -> Vec<Event> {
        self.disarm();
        // A replayed bare Escape counts as the delivered press: when its
        // release later arrives split (`ESC` + `[27;1:3u`), the guard must
        // swallow the report instead of synthesizing a second press for one
        // physical keypress. Every replay path (watch expiry, guard disable)
        // shares this latch. (4837006853)
        if self.held.iter().any(|event| {
            matches!(
                event,
                Event::Key(KeyEvent { code: KeyCode::Esc, modifiers, .. })
                    if modifiers.is_empty()
            )
        }) {
            self.esc_press_out = true;
        }
        // `esc_press_out` survives: no second press after expiry.
        std::mem::take(&mut self.held)
    }

    fn replay_with(&mut self, event: Event) -> Vec<Event> {
        let mut replayed = self.replay();
        replayed.push(event);
        replayed
    }

    /// Deliver the current event, flushing anything held first so arrival
    /// order holds; a mid-watch violation means the held events were human.
    fn pass(&mut self, event: Event) -> GuardOutcome {
        if self.phase == CsiTailPhase::Idle {
            return GuardOutcome::Pass(vec![event]);
        }
        GuardOutcome::Pass(self.replay_with(event))
    }

    fn hold(&mut self, event: Event, now: Instant) -> GuardOutcome {
        self.held.push(event);
        self.last_at = Some(now);
        GuardOutcome::Held
    }

    /// Absolute deadline of the running watch, if any. Armed and Post holds
    /// are short (their continuation arrives within the same burst or not at
    /// all); a Tail dies with the burst pace: report bytes never pause.
    pub(super) fn pending_deadline(&self) -> Option<Instant> {
        match self.phase {
            CsiTailPhase::Idle => None,
            CsiTailPhase::Armed | CsiTailPhase::Post => {
                self.started.map(|started| started + CSI_TAIL_HOLD_TIMEOUT)
            }
            CsiTailPhase::Tail => self.last_at.map(|last| last + CSI_TAIL_INTER_BYTE * 2),
        }
    }

    fn expired(&self, now: Instant) -> bool {
        self.pending_deadline()
            .is_some_and(|deadline| now >= deadline)
    }

    fn plain_ascii_char(code: &KeyCode, modifiers: &KeyModifiers) -> Option<char> {
        let KeyCode::Char(ch) = *code else {
            return None;
        };
        (modifiers.is_empty() || *modifiers == KeyModifiers::SHIFT)
            .then_some(ch)
            .filter(|ch| ch.is_ascii())
    }

    fn tail_param(byte: u8) -> bool {
        matches!(byte, b'0'..=b'9' | b';' | b':' | b'<' | b'?')
    }

    fn burst_paced(&self, now: Instant) -> bool {
        self.last_at
            .is_some_and(|last| now.duration_since(last) < CSI_TAIL_INTER_BYTE)
    }

    /// An intact, already-decoded release of a plain Escape closes the
    /// keypress whose press was already delivered (replayed bare Escape or
    /// split press report). Clear the latch after the release passes through,
    /// or a later split release swallows a fresh tap together with its held
    /// press head and the tap never reaches the app. (4837006853)
    fn note_intact_esc_release(&mut self, key: &KeyEvent) {
        if key.kind == KeyEventKind::Release && key.code == KeyCode::Esc && key.modifiers.is_empty()
        {
            self.esc_press_out = false;
        }
    }

    /// Offer one event to the guard.
    pub(super) fn push(&mut self, event: Event, now: Instant) -> GuardOutcome {
        if !self.enabled() {
            if self.phase != CsiTailPhase::Idle {
                let outcome = GuardOutcome::Pass(self.replay_with(event.clone()));
                if let Event::Key(key) = &event {
                    self.note_intact_esc_release(key);
                }
                return outcome;
            }
            return GuardOutcome::Pass(vec![event]);
        }
        if self.expired(now) {
            // Deadline passed with no completion: replay the held human
            // input in arrival order. A fresh bare Escape is a new report's
            // head and re-arms instead of passing.
            let replayed = self.replay();
            if matches!(
                &event,
                Event::Key(KeyEvent { code: KeyCode::Esc, modifiers, kind: KeyEventKind::Press, .. })
                    if modifiers.is_empty()
            ) {
                self.phase = CsiTailPhase::Armed;
                self.started = Some(now);
                self.hold(event, now);
                return GuardOutcome::Pass(replayed);
            }
            let mut replayed = replayed;
            replayed.push(event.clone());
            if let Event::Key(key) = &event {
                self.note_intact_esc_release(key);
            }
            return GuardOutcome::Pass(replayed);
        }
        let Event::Key(key) = event else {
            return self.pass(event);
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            let event = Event::Key(key);
            let outcome = self.pass(event);
            self.note_intact_esc_release(&key);
            return outcome;
        }
        match self.phase {
            CsiTailPhase::Idle => self.push_idle(key, now),
            CsiTailPhase::Armed => self.push_armed(key, now),
            CsiTailPhase::Tail => self.push_tail(key, now),
            CsiTailPhase::Post => self.push_post(key, now),
        }
    }

    fn push_idle(&mut self, key: KeyEvent, now: Instant) -> GuardOutcome {
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.phase = CsiTailPhase::Armed;
            self.started = Some(now);
            return self.hold(Event::Key(key), now);
        }
        GuardOutcome::Pass(vec![Event::Key(key)])
    }

    fn push_armed(&mut self, key: KeyEvent, now: Instant) -> GuardOutcome {
        let event = Event::Key(key);
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            // A doubled escape head (`ESC ESC [ ...`) holds and keeps waiting.
            return self.hold(event, now);
        }
        let Some(ch) = Self::plain_ascii_char(&key.code, &key.modifiers) else {
            return self.pass(event);
        };
        if ch == ']' {
            // Split OSC reply head: the report reassembler owns the stream.
            return self.pass(event);
        }
        // A split CSI report always continues with its introducer (`ESC [`).
        if ch == '[' && self.burst_paced(now) {
            self.phase = CsiTailPhase::Tail;
            self.body.push(b'[');
            return self.hold(event, now);
        }
        // A human pressed Escape and typed: a split legacy chord cannot
        // occur here (chords arrive as complete CSI reports while jcode owns
        // the kitty push, and without it this guard is off).
        self.pass(event)
    }

    fn push_tail(&mut self, key: KeyEvent, now: Instant) -> GuardOutcome {
        let event = Event::Key(key);
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            // Reports never embed a bare escape; this is fresh input.
            return self.pass(event);
        }
        let Some(ch) = Self::plain_ascii_char(&key.code, &key.modifiers) else {
            return self.pass(event);
        };
        if !self.burst_paced(now) {
            // Report bytes arrive in one burst; typing cannot keep pace.
            return self.pass(event);
        }
        if self.body.len() >= CSI_TAIL_MAX_LEN {
            return self.pass(event);
        }
        let byte = ch as u8;
        if Self::tail_param(byte) {
            self.body.push(byte);
            return self.hold(event, now);
        }
        if (0x40..=0x7e).contains(&byte) {
            self.body.push(byte);
            // Hold the final byte too: a replay after a failed grammar match must include it.
            self.hold(event, now);
            return self.complete(now);
        }
        self.pass(event)
    }

    /// The grammar completed: reconstruct what the report carried.
    fn complete(&mut self, now: Instant) -> GuardOutcome {
        let body = std::mem::take(&mut self.body);
        let held = std::mem::take(&mut self.held);
        // Unconsumed finals (`[2x`, cursor replies like `1;3R`) replay;
        // headless tails (`35;49;28M`) need a separator so fast typing
        // like `1M` replays instead of disappearing as report noise.
        let report_final = matches!(body.last(), Some(b'I' | b'O' | b'M' | b'm' | b'u'));
        let report_shape = report_final
            && (body.starts_with(b"[") || body.iter().any(|&b| b == b';' || b == b'<'));
        self.disarm();
        let outcome = match self.parse_report(&body) {
            Some(event) => GuardOutcome::Pass(vec![event]),
            None if report_shape => GuardOutcome::Drop,
            None => GuardOutcome::Pass(held),
        };
        // Keep watching briefly: another report may follow with its head
        // consumed, leaking only grammar bytes. Consumed heads can leave
        // `[O35;49;28M`; the separator requirement preserves typing like `1M`.
        self.phase = CsiTailPhase::Post;
        self.started = Some(now);
        self.last_at = Some(now);
        outcome
    }

    fn push_post(&mut self, key: KeyEvent, now: Instant) -> GuardOutcome {
        let event = Event::Key(key);
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            // The next report's split head: arm on it.
            self.phase = CsiTailPhase::Armed;
            self.started = Some(now);
            return self.hold(event, now);
        }
        let Some(ch) = Self::plain_ascii_char(&key.code, &key.modifiers) else {
            return self.pass(event);
        };
        // A consumed head can leave `[O35;49;28M`; the separator requirement
        // in `complete` preserves typing like `1M`.
        if Self::tail_param(ch as u8) && self.burst_paced(now) {
            self.phase = CsiTailPhase::Tail;
            self.body.push(ch as u8);
            return self.hold(event, now);
        }
        self.pass(event)
    }

    /// Reconstruct one report from its matched tail bytes.
    fn parse_report(&mut self, body: &[u8]) -> Option<Event> {
        let body = body.strip_prefix(b"[")?;
        let final_byte = *body.last()?;
        let params = std::str::from_utf8(&body[..body.len() - 1]).ok()?;
        match final_byte {
            b'I' if params.is_empty() => Some(Event::FocusGained),
            b'O' if params.is_empty() => Some(Event::FocusLost),
            b'M' => Self::parse_sgr_mouse(params, false),
            b'm' => Self::parse_sgr_mouse(params, true),
            b'u' => self.parse_csi_u(params),
            // Other replies (device attributes, keyboard flags) and split-head
            // noise: consumed with no reconstruction.
            _ => None,
        }
    }

    /// SGR mouse report (`CSI < cb ; cx ; cy M/m`), mirroring crossterm's
    /// decoder so a split report still delivers the click.
    fn parse_sgr_mouse(params: &str, released: bool) -> Option<Event> {
        let params = params.strip_prefix('<')?;
        let mut parts = params.split(';');
        let cb: u8 = parts.next()?.parse().ok()?;
        let cx: u16 = parts.next()?.parse().ok()?;
        let cy: u16 = parts.next()?.parse().ok()?;
        // Extra parameters (a trailing `;`) are ignored, like crossterm.
        let button = (cb & 0b0000_0011) | ((cb & 0b1100_0000) >> 4);
        let dragging = cb & 0b0010_0000 == 0b0010_0000;
        let mut modifiers = KeyModifiers::NONE;
        if cb & 0b0000_0100 != 0 {
            modifiers |= KeyModifiers::SHIFT;
        }
        if cb & 0b0000_1000 != 0 {
            modifiers |= KeyModifiers::ALT;
        }
        if cb & 0b0001_0000 != 0 {
            modifiers |= KeyModifiers::CONTROL;
        }
        let kind = match (button, dragging) {
            (0, false) => MouseEventKind::Down(MouseButton::Left),
            (1, false) => MouseEventKind::Down(MouseButton::Middle),
            (2, false) => MouseEventKind::Down(MouseButton::Right),
            (0, true) => MouseEventKind::Drag(MouseButton::Left),
            (1, true) => MouseEventKind::Drag(MouseButton::Middle),
            (2, true) => MouseEventKind::Drag(MouseButton::Right),
            (3, false) => MouseEventKind::Up(MouseButton::Left),
            (3, true) | (4, true) | (5, true) => MouseEventKind::Moved,
            (4, false) => MouseEventKind::ScrollUp,
            (5, false) => MouseEventKind::ScrollDown,
            (6, false) => MouseEventKind::ScrollLeft,
            (7, false) => MouseEventKind::ScrollRight,
            _ => return None,
        };
        let kind = if released {
            match kind {
                MouseEventKind::Down(button) => MouseEventKind::Up(button),
                other => other,
            }
        } else {
            kind
        };
        Some(Event::Mouse(MouseEvent {
            kind,
            // SGR reports 1-based coordinates; crossterm delivers 0-based.
            column: cx.saturating_sub(1),
            row: cy.saturating_sub(1),
            modifiers,
        }))
    }

    /// Kitty `CSI u` key report, mirroring crossterm's decoder for keys that
    /// can arrive split; functional codepoints (0xE000+) only arrive intact
    /// and are dropped rather than mis-decoded.
    fn parse_csi_u(&mut self, params: &str) -> Option<Event> {
        let mut parts = params.split(';');
        let codepoints = parts.next()?;
        // REPORT_ALTERNATE_KEYS appends `:alternates` after the key code.
        let mut codepoint_parts = codepoints.split(':');
        let code: u32 = codepoint_parts.next()?.parse().ok()?;
        let mods_and_kind = parts.next().unwrap_or("");
        let (mods, kind) = mods_and_kind
            .split_once(':')
            .unwrap_or((mods_and_kind, "1"));
        let mods: u8 = if mods.is_empty() {
            1
        } else {
            mods.parse().ok()?
        };
        let kind: u8 = kind.parse().ok()?;
        // A third parameter (text-as-codepoints) is ignored, like crossterm.
        // With Shift held the first alternate is the shifted character;
        // use it and drop SHIFT, like crossterm (`50:64;2u` -> Char('@')).
        let modifiers = Self::kitty_modifiers(mods);
        let (key, modifiers) = match modifiers
            .contains(KeyModifiers::SHIFT)
            .then(|| {
                codepoint_parts
                    .next()
                    .and_then(|part| part.parse::<u32>().ok())
                    .and_then(char::from_u32)
            })
            .flatten()
        {
            Some(shifted) => (
                Some(KeyCode::Char(shifted)),
                modifiers & !KeyModifiers::SHIFT,
            ),
            None => (Self::csi_u_key(code, &modifiers), modifiers),
        };
        if kind == 3 {
            // A release-only tap (`ESC [27;1:3u` with no press report
            // before it) reconstructs the press; a real press half already
            // delivered one, so the release is swallowed. (4837006853)
            let esc = KeyCode::Esc;
            if code == 27 && mods == 1 && !self.esc_press_out {
                return Some(Self::key_event(
                    esc,
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ));
            }
            if code == 27 {
                // The press this release belongs to was already delivered
                // (split press report or replayed bare Escape): swallow the
                // release and clear the latch so the next keypress starts
                // fresh. (4837006853)
                self.esc_press_out = false;
                return None;
            }
            let key = key?;
            return Some(Self::key_event(key, modifiers, KeyEventKind::Release));
        }
        if code == 27 && mods == 1 {
            // A real split press half; arm the latch so its release is
            // swallowed. (4837006853)
            self.esc_press_out = true;
        }
        let kind = match kind {
            1 => KeyEventKind::Press,
            2 => KeyEventKind::Repeat,
            _ => return None,
        };
        let key = key?;
        Some(Self::key_event(key, modifiers, kind))
    }

    /// Map a kitty `CSI u` codepoint to the crossterm `KeyCode` for keys that
    /// can arrive split; functional codepoints (keypad block and the
    /// private-use area U+E000..U+F8FF) only arrive intact and are dropped.
    fn csi_u_key(code: u32, modifiers: &KeyModifiers) -> Option<KeyCode> {
        match char::from_u32(code)? {
            '\x1b' => Some(KeyCode::Esc),
            '\r' => Some(KeyCode::Enter),
            '\t' => {
                if modifiers.contains(KeyModifiers::SHIFT) {
                    Some(KeyCode::BackTab)
                } else {
                    Some(KeyCode::Tab)
                }
            }
            '\x7f' => Some(KeyCode::Backspace),
            _ if (57399..=57427).contains(&code) => Some(Self::keypad_or_arrow(code)),
            // Kitty reserves U+E000..U+F8FF for functional keys: keep
            // dropping those, but real text above the area must come through.
            _ if (57344..=63743).contains(&code) => None,
            ch if !ch.is_control() => Some(KeyCode::Char(ch)),
            _ => None,
        }
    }

    fn kitty_modifiers(mods: u8) -> KeyModifiers {
        let mask = mods.saturating_sub(1);
        let mut modifiers = KeyModifiers::NONE;
        if mask & 1 != 0 {
            modifiers |= KeyModifiers::SHIFT;
        }
        if mask & 2 != 0 {
            modifiers |= KeyModifiers::ALT;
        }
        if mask & 4 != 0 {
            modifiers |= KeyModifiers::CONTROL;
        }
        if mask & 8 != 0 {
            modifiers |= KeyModifiers::SUPER;
        }
        if mask & 16 != 0 {
            modifiers |= KeyModifiers::HYPER;
        }
        if mask & 32 != 0 {
            modifiers |= KeyModifiers::META;
        }
        modifiers
    }

    /// Kitty's functional-key codepoints, mirroring crossterm's decoder so a
    /// split report still delivers the key; keypad digits stay plain chars.
    fn keypad_or_arrow(code: u32) -> KeyCode {
        match code {
            57399 => KeyCode::Char('0'),
            57400 => KeyCode::Char('1'),
            57401 => KeyCode::Char('2'),
            57402 => KeyCode::Char('3'),
            57403 => KeyCode::Char('4'),
            57404 => KeyCode::Char('5'),
            57405 => KeyCode::Char('6'),
            57406 => KeyCode::Char('7'),
            57407 => KeyCode::Char('8'),
            57408 => KeyCode::Char('9'),
            57409 => KeyCode::Char('.'),
            57410 => KeyCode::Char('/'),
            57411 => KeyCode::Char('*'),
            57412 => KeyCode::Char('-'),
            57413 => KeyCode::Char('+'),
            57414 => KeyCode::Enter,
            57415 => KeyCode::Char('='),
            57416 => KeyCode::Char(','),
            57417 => KeyCode::Left,
            57418 => KeyCode::Right,
            57419 => KeyCode::Up,
            57420 => KeyCode::Down,
            57421 => KeyCode::PageUp,
            57422 => KeyCode::PageDown,
            57423 => KeyCode::Home,
            57424 => KeyCode::End,
            57425 => KeyCode::Insert,
            57426 => KeyCode::Delete,
            57427 => KeyCode::KeypadBegin,
            _ => KeyCode::Null,
        }
    }

    fn key_event(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))
    }

    /// Deadline expiry for the shared readers: replay whatever was held to
    /// the ready queue, bypassing the guard (it would re-arm on the same
    /// escape) but still flowing through the report reassembler.
    pub(super) fn tick_expire(&mut self, now: Instant) -> Option<Vec<Event>> {
        let expired = self.expired(now);
        expired.then(|| self.replay())
    }
}
