//! Startup and runtime terminal-background queries using the crossterm reader.
//!
//! Never run colorsaurus once an event reader exists: two stdin readers race
//! and a color report can become composer input. Crossterm 0.29 decodes OSC
//! reports as Alt+] / ordinary characters / Alt+\\ (or Ctrl+G). Intercept them
//! before *any* picker, shortcut, or composer sees them. The async reader and
//! synchronous burst drains share this filter, just like crossterm's reader.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
#[cfg(test)]
use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use futures::Stream;
use jcode_tui_style::ThemeMode;
use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

mod csi_tail_guard;
#[cfg(test)]
use csi_tail_guard::CSI_TAIL_HOLD_TIMEOUT;
#[cfg(test)]
use csi_tail_guard::CsiTailPhase;
use csi_tail_guard::{CsiTailGuard, GuardOutcome};

const QUERY_INTERVAL: Duration = Duration::from_secs(5);
/// Query cadence once the terminal reported FocusLost: regaining focus
/// queries immediately; parked clients stop waking the terminal.
const UNFOCUSED_QUERY_INTERVAL: Duration = Duration::from_secs(60);
/// No user input for this long means background-pane query cadence: focus
/// reports alone are not enough (a terminal may not send them), and each
/// query reply wakes the input thread, measured at ~1 wakeup/s per client.
const INPUT_IDLE_AFTER: Duration = Duration::from_secs(60);
/// How often to re-check whether runtime queries became enabled when
/// nothing else needs the timer.
const DISABLED_RECHECK_INTERVAL: Duration = Duration::from_secs(60);
const PREFIX_TIMEOUT: Duration = Duration::from_millis(250);
const REPORT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REPORT_LEN: usize = 40;

static THEME_REDRAW_PENDING: AtomicBool = AtomicBool::new(false);

pub(super) fn theme_redraw_pending() -> bool {
    THEME_REDRAW_PENDING.load(Ordering::Relaxed)
}

pub(super) fn take_theme_redraw() -> bool {
    THEME_REDRAW_PENDING.swap(false, Ordering::Relaxed)
}

#[derive(Default)]
struct ColorReports {
    held: Vec<Event>,
    body: String,
    started: Option<Instant>,
    /// When the last report byte was held: fragmented replies over ssh or a
    /// slow pty stretch the introducer past the stray-input timeout, so
    /// expiry measures inactivity, not total duration.
    last_held: Option<Instant>,
    ready: VecDeque<Event>,
    mode: Option<ThemeMode>,
    expecting_until: Option<Instant>,
    split_escape: bool,
}

impl ColorReports {
    fn recognized(&self) -> bool {
        self.body.starts_with("11;rgb:") || self.body.starts_with("11;rgba:")
    }

    fn reset(&mut self, replay: bool) {
        if replay {
            self.ready.extend(self.held.drain(..));
        } else {
            self.held.clear();
        }
        self.body.clear();
        self.started = None;
        self.last_held = None;
        self.split_escape = false;
    }

    /// When the in-flight report (if any) must be expired: the unrecognized
    /// prefix keeps its inactivity clock (a slow pty can stretch the whole
    /// introducer past the stray-input timeout), but a recognized report must
    /// not gain time from later typing, or keys after a stalled reply drop.
    fn deadline(&self) -> Option<Instant> {
        let anchor = if self.recognized() {
            self.started
        } else {
            self.last_held
        };
        let timeout = if self.recognized() {
            REPORT_TIMEOUT
        } else {
            PREFIX_TIMEOUT
        };
        anchor.map(|at| at + timeout)
    }

    fn expire(&mut self, now: Instant) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            // Replay an ordinary Alt+] chord, but never replay half a report.
            self.reset(!self.recognized());
        }
    }

    fn push(&mut self, event: Event, now: Instant) {
        self.expire(now);
        let Event::Key(key) = &event else {
            if !self.recognized() {
                self.reset(true);
            }
            self.ready.push_back(event);
            return;
        };
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            self.ready.push_back(event);
            return;
        }
        // A read ending exactly after ESC makes crossterm emit a bare Escape
        // key. Reassemble only an expected query's introducer, or the
        // terminator of a report already being consumed.
        if self.split_escape {
            let plain = key.modifiers.is_empty();
            if self.body.is_empty() && key.code == KeyCode::Char(']') && plain {
                self.split_escape = false;
                self.held.push(event);
                self.last_held = Some(now);
                return;
            }
            if self.recognized() && key.code == KeyCode::Char('\\') && plain {
                self.mode = parse_background_report(&self.body);
                self.expecting_until = None;
                self.reset(false);
                return;
            }
            if self.recognized() {
                let escape = self.held.pop();
                self.reset(false);
                if let Some(escape) = escape {
                    self.ready.push_back(escape);
                }
            } else {
                self.reset(true);
            }
        }
        if key.code == KeyCode::Esc
            && key.modifiers.is_empty()
            && (self.recognized()
                || (self.started.is_none()
                    && self.expecting_until.is_some_and(|until| now < until)))
        {
            self.started.get_or_insert(now);
            self.split_escape = true;
            self.held.push(event);
            self.last_held = Some(now);
            return;
        }
        if key.code == KeyCode::Char(']') && key.modifiers == KeyModifiers::ALT {
            self.reset(!self.recognized());
            self.started = Some(now);
            self.held.push(event);
            self.last_held = Some(now);
            return;
        }
        if self.started.is_none() {
            self.ready.push_back(event);
            return;
        }
        let terminator = (key.code == KeyCode::Char('\\') && key.modifiers == KeyModifiers::ALT)
            || (key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL);
        if terminator && self.recognized() {
            self.mode = parse_background_report(&self.body);
            self.expecting_until = None;
            self.reset(false);
            return;
        }
        if let KeyCode::Char(ch) = key.code
            && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT)
            && ch.is_ascii()
        {
            self.body.push(ch);
            self.held.push(event);
            self.last_held = Some(now);
            let prefix = "11;rgb:".starts_with(&self.body) || "11;rgba:".starts_with(&self.body);
            if self.body.len() > MAX_REPORT_LEN || (!prefix && !self.recognized()) {
                self.reset(!self.recognized());
            }
        } else {
            self.reset(!self.recognized());
            self.ready.push_back(event);
        }
    }
}

fn parse_background_report(body: &str) -> Option<ThemeMode> {
    let (rgb, count) = if let Some(rgb) = body.strip_prefix("11;rgb:") {
        (rgb, 3)
    } else {
        (body.strip_prefix("11;rgba:")?, 4)
    };
    let components: Vec<_> = rgb.split('/').collect();
    if components.len() != count {
        return None;
    }
    let mut channels = Vec::with_capacity(count);
    for component in components {
        if !(1..=4).contains(&component.len()) || !component.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let value = match u32::from_str_radix(component, 16) {
            Ok(value) => value,
            Err(error) => {
                crate::logging::debug(&format!("Invalid terminal color component: {error}"));
                return None;
            }
        };
        let max = (1u32 << (component.len() * 4)) - 1;
        channels.push((value * u32::from(u16::MAX) / max) as u16);
    }
    let background = terminal_colorsaurus::Color::rgb(channels[0], channels[1], channels[2]);
    Some(if background.perceived_lightness() > 0.5 {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    })
}

#[derive(Default)]
struct RuntimeTheme {
    reports: ColorReports,
    csi_guard: CsiTailGuard,
    last_query: Option<Instant>,
    cache_query_at: Option<Instant>,
    /// Result of the last `runtime_queries_enabled` check, so the next wake
    /// does not repeat its isatty/env probes on every poll.
    queries_enabled: bool,
    /// True once the terminal reported FocusLost; terminals without focus
    /// reporting keep the focused cadence.
    unfocused: bool,
    /// When the last user event was delivered. Color reports never count.
    last_input: Option<Instant>,
}

impl RuntimeTheme {
    fn push_event(&mut self, event: Event) {
        push_raw_event(self, event, Instant::now());
    }

    /// Stop at the first input or complete reply. Neither is removed from
    /// the filter here, so priming the first frame never consumes a key.
    fn read_available(&mut self) -> io::Result<()> {
        for _ in 0..64 {
            if !self.reports.ready.is_empty()
                || self.reports.mode.is_some()
                || !crossterm::event::poll(Duration::ZERO)?
            {
                break;
            }
            self.push_event(crossterm::event::read()?);
        }
        Ok(())
    }

    fn apply_background(&mut self) -> bool {
        if let Some(mode) = self.reports.mode.take()
            && super::theme_detect::auto_theme_enabled()
            && mode != jcode_tui_style::theme_mode()
        {
            jcode_tui_style::set_theme_mode(mode);
            return true;
        }
        false
    }

    fn note_focus(&mut self, event: &Event) {
        match event {
            Event::FocusGained => self.unfocused = false,
            Event::FocusLost => self.unfocused = true,
            _ => {}
        }
    }

    fn note_input(&mut self, event: &Event, now: Instant) {
        if *event != Event::FocusLost {
            self.last_input = Some(now);
        }
    }

    fn timer_query_interval(&self, now: Instant) -> Duration {
        let input_idle = self
            .last_input
            .is_none_or(|at| now.saturating_duration_since(at) >= INPUT_IDLE_AFTER);
        if self.unfocused || input_idle {
            UNFOCUSED_QUERY_INTERVAL
        } else {
            QUERY_INTERVAL
        }
    }

    /// Earliest instant the timer has work to do: expire a held report, read
    /// the tmux cache, or send the next periodic query. An idle client used
    /// to tick every 250ms forever just in case one was pending.
    fn next_wake(&self, now: Instant) -> Instant {
        let mut at = now + DISABLED_RECHECK_INTERVAL;
        if let Some(deadline) = self.reports.deadline() {
            at = at.min(deadline);
        }
        if let Some(deadline) = self.csi_guard.pending_deadline() {
            at = at.min(deadline);
        }
        if let Some(cache_query_at) = self.cache_query_at {
            at = at.min(cache_query_at);
        }
        if self.queries_enabled {
            at = at.min(
                self.last_query
                    .map_or(now, |last| last + self.timer_query_interval(now)),
            );
        }
        at
    }
}

fn runtime() -> &'static Mutex<RuntimeTheme> {
    static RUNTIME: OnceLock<Mutex<RuntimeTheme>> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Mutex::new(RuntimeTheme {
            // A re-executed background client stays on the slow query cadence.
            unfocused: !crate::tui::focus_carryover::initial_focus(),
            ..RuntimeTheme::default()
        })
    })
}

fn background_query(passthrough: bool) -> &'static [u8] {
    if passthrough {
        // tmux caches ordinary OSC 11 replies at attachment; ask the outer
        // terminal directly, doubling ESC bytes inside its DCS envelope.
        b"\x1bPtmux;\x1b\x1b]11;?\x1b\x1b\\\x1b\\"
    } else {
        b"\x1b]11;?\x1b\\"
    }
}

fn tmux_passthrough_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let term = jcode_env::var_os("TERM")
            .map_or_else(String::new, |value| value.to_string_lossy().into_owned());
        if jcode_env::var_os("TMUX").is_none()
            || !(term.starts_with("tmux") || term.starts_with("screen"))
        {
            return false;
        }
        use std::process::Stdio;
        let Ok(mut child) = jcode_env::command("tmux")
            .args(["show-options", "-Apv", "allow-passthrough"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        // Only once per TUI, bounded so a broken/missing mux cannot stall input.
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    return child
                        .wait_with_output()
                        .is_ok_and(|output| matches!(output.stdout.trim_ascii(), b"on" | b"all"));
                }
                Ok(Some(_)) => return false,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                _ => {
                    if let Err(error) = child.kill() {
                        crate::logging::debug(&format!("Failed to stop tmux probe: {error}"));
                    }
                    if let Err(error) = child.wait() {
                        crate::logging::debug(&format!("Failed to reap tmux probe: {error}"));
                    }
                    return false;
                }
            }
        }
    })
}

/// Overlap the OSC round trip with app setup, never a separate stdin reader.
pub(super) fn request_initial_theme() {
    if !super::theme_detect::runtime_queries_enabled() {
        return;
    }
    let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
    let now = Instant::now();
    // Ask tmux for its cached color now. Leave the live passthrough check
    // (which may launch a subprocess) to the regular event loop.
    if !super::inside_tmux() {
        state.last_query = Some(now);
    }
    write_background_query(&mut state, now, false);
}

fn query_if_due(state: &mut RuntimeTheme, now: Instant, focused: bool) {
    state.queries_enabled = super::theme_detect::runtime_queries_enabled();
    if !state.queries_enabled {
        return;
    }
    if state.cache_query_at.is_some_and(|at| now >= at) {
        state.cache_query_at = None;
        // tmux consumes outer-terminal color replies to update its cache;
        // read it on the next timer tick without blocking input or stdin.
        write_background_query(state, now, false);
        return;
    }
    let interval = if focused {
        Duration::from_secs(1)
    } else {
        state.timer_query_interval(now)
    };
    if state
        .last_query
        .is_some_and(|last| now.duration_since(last) < interval)
    {
        return;
    }
    state.last_query = Some(now);
    let passthrough = tmux_passthrough_enabled();
    if passthrough {
        state.cache_query_at = Some(now + PREFIX_TIMEOUT);
    }
    write_background_query(state, now, passthrough);
}

fn write_background_query(state: &mut RuntimeTheme, now: Instant, passthrough: bool) {
    // Query only the background. No stdin read and no blocking response wait.
    let query = background_query(passthrough);
    let mut stdout = io::stdout().lock();
    if stdout
        .write_all(query)
        .and_then(|()| stdout.flush())
        .is_ok()
    {
        state.reports.expecting_until = Some(now + REPORT_TIMEOUT);
    }
}

fn take_event(state: &mut RuntimeTheme) -> Option<Event> {
    if state.apply_background() {
        THEME_REDRAW_PENDING.store(true, Ordering::Relaxed);
        // Reuse the existing resize invalidation/redraw path without a
        // keypress or focus change; the dimensions stay intact.
        if let Ok((width, height)) = crossterm::terminal::size() {
            return Some(Event::Resize(width, height));
        }
    }
    let event = state.reports.ready.pop_front()?;
    state.note_input(&event, Instant::now());
    Some(event)
}

/// Feed one raw crossterm event through the CSI-tail guard, then the color
/// report filter. Guard-held events reach neither; replayed bursts and guard
/// passes land in `reports.ready` in arrival order.
fn push_raw_event(state: &mut RuntimeTheme, event: Event, now: Instant) {
    match state.csi_guard.push(event, now) {
        GuardOutcome::Pass(events) => {
            for event in events {
                state.note_focus(&event);
                if event == Event::FocusGained {
                    query_if_due(state, now, true);
                }
                state.reports.push(event, now);
            }
        }
        GuardOutcome::Drop => {}
        GuardOutcome::Held => {}
    }
}

/// Nonblocking burst drain with the same report filter as [`EventStream`]:
/// None means there is currently no user event, even if report bytes were
/// consumed (the async reader delivers any remaining report/replay).
pub(super) fn try_read() -> io::Result<Option<Event>> {
    let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
    expire_guard_into(&mut state);
    state.read_available()?;
    Ok(take_event(&mut state))
}

/// Crossterm's event stream, with nonblocking periodic OSC 11 queries and report
/// filtering. The timer is polled even during LLM output and tool execution.
pub(super) struct EventStream {
    inner: crossterm::event::EventStream,
    tick: Pin<Box<tokio::time::Sleep>>,
    /// Deadline `tick` is currently armed for.
    armed: Instant,
}

impl EventStream {
    pub(super) fn new() -> Self {
        // Use a prompt reply for the first frame without delaying a silent
        // terminal. A partial reply or queued paste stays in the same filter.
        let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
        if state.reports.expecting_until.is_some() {
            if let Err(error) = state.read_available() {
                crate::logging::debug(&format!("Initial terminal event poll failed: {error}"));
            }
            state.apply_background();
        }
        drop(state);
        Self {
            inner: crossterm::event::EventStream::new(),
            tick: Box::pin(tokio::time::sleep(Duration::ZERO)),
            armed: Instant::now(),
        }
    }

    /// Fire the periodic tick early enough to expire a guard hold on time.
    fn shorten_tick(&mut self, state: &RuntimeTheme) {
        let Some(deadline) = state.csi_guard.pending_deadline() else {
            return;
        };
        let deadline = tokio::time::Instant::from_std(deadline);
        let normal = tokio::time::Instant::now() + PREFIX_TIMEOUT;
        self.tick.as_mut().reset(deadline.min(normal));
    }

    /// Arm the timer for the next instant it has work; `fired` re-arms
    /// unconditionally. A pending guard hold always moves the deadline in:
    /// it is shorter than the query cadence, and skipping it would release
    /// a held Escape seconds late.
    fn rearm(&mut self, state: &RuntimeTheme, fired: bool, cx: &mut Context<'_>) {
        let now = Instant::now();
        let want = state.next_wake(now);
        if !fired && want >= self.armed && state.csi_guard.pending_deadline().is_none() {
            return;
        }
        self.armed = want;
        self.tick
            .as_mut()
            .reset(tokio::time::Instant::from_std(want));
        if self.tick.as_mut().poll(cx).is_ready() {
            cx.waker().wake_by_ref();
        }
    }

    fn poll_events(
        &mut self,
        state: &mut RuntimeTheme,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Event>>> {
        if let Some(event) = take_event(state) {
            return Poll::Ready(Some(Ok(event)));
        }
        // Bound the work per poll while draining the key-shaped color report.
        for _ in 0..64 {
            match Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Ready(Some(Ok(event))) => {
                    state.push_event(event);
                    if let Some(event) = take_event(state) {
                        return Poll::Ready(Some(Ok(event)));
                    }
                }
                other => {
                    if other.is_pending() {
                        self.shorten_tick(state);
                    }
                    return other;
                }
            }
        }
        self.shorten_tick(state);
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

impl Stream for EventStream {
    type Item = io::Result<Event>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
        // Poll the timer first so a continuously-ready input stream cannot
        // starve a theme refresh (it only writes a tiny query every 5s).
        let fired = this.tick.as_mut().poll(cx).is_ready();
        if fired {
            let now = Instant::now();
            state.reports.expire(now);
            expire_guard_into(&mut state);
            query_if_due(&mut state, now, false);
        }
        let result = this.poll_events(&mut state, cx);
        // Arm after draining input: a report that just started being held needs
        // its expiry timer, and a query just sent moves the next one out.
        this.rearm(&state, fired, cx);
        result
    }
}

/// Expire an overdue guard hold, replaying human input into the report
/// reassembler. Replays must bypass the guard itself: feeding them through
/// would arm on the same bare escape all over again.
fn expire_guard_into(state: &mut RuntimeTheme) {
    let now = Instant::now();
    if let Some(events) = state.csi_guard.tick_expire(now) {
        for event in events {
            state.reports.push(event, now);
        }
    }
}

#[cfg(test)]
mod tests {
    include!("terminal_events_replay_tests.rs");

    #[test]
    fn background_queries_bypass_tmux_cache_only_with_passthrough() {
        assert_eq!(super::background_query(false), b"\x1b]11;?\x1b\\");
        assert_eq!(
            super::background_query(true),
            b"\x1bPtmux;\x1b\x1b]11;?\x1b\x1b\\\x1b\\"
        );
    }
    use super::*;
    use crossterm::event::KeyEvent;

    #[test]
    fn idle_timer_sleeps_until_the_next_query_instead_of_polling() {
        let now = Instant::now();
        let mut state = RuntimeTheme::default();
        // Queries disabled and nothing held: only the slow enablement recheck.
        assert_eq!(state.next_wake(now), now + DISABLED_RECHECK_INTERVAL);

        state.queries_enabled = true;
        assert_eq!(state.next_wake(now), now, "first query is due at once");
        state.last_query = Some(now);
        // No user input yet: a parked client keeps the slow cadence even if it
        // believes it is focused.
        assert_eq!(state.next_wake(now), now + UNFOCUSED_QUERY_INTERVAL);
        state.note_input(&key('x', KeyModifiers::NONE), now);
        assert_eq!(state.next_wake(now), now + QUERY_INTERVAL);
        assert!(QUERY_INTERVAL > PREFIX_TIMEOUT * 4);
        // Input went quiet: back to the slow cadence. Typing again makes the
        // overdue query due at once.
        let later = now + INPUT_IDLE_AFTER;
        assert_eq!(state.next_wake(later), now + UNFOCUSED_QUERY_INTERVAL);
        state.note_input(&key('x', KeyModifiers::NONE), later);
        assert_eq!(state.next_wake(later), now + QUERY_INTERVAL);
        state.note_input(&Event::FocusLost, later + INPUT_IDLE_AFTER);
        assert_eq!(state.last_input, Some(later), "losing focus is not input");
        state.note_input(&key('x', KeyModifiers::NONE), now);

        state.note_focus(&Event::FocusLost);
        assert_eq!(state.next_wake(now), now + UNFOCUSED_QUERY_INTERVAL);
        state.note_focus(&Event::FocusGained);
        assert_eq!(state.next_wake(now), now + QUERY_INTERVAL);
    }

    #[test]
    fn held_report_and_tmux_cache_read_pull_the_timer_in() {
        let now = Instant::now();
        let mut state = RuntimeTheme {
            queries_enabled: true,
            last_query: Some(now),
            last_input: Some(now),
            ..RuntimeTheme::default()
        };
        // An Alt+] chord held as a possible report prefix must replay after
        // PREFIX_TIMEOUT even if no further input arrives.
        state.reports.push(key(']', KeyModifiers::ALT), now);
        assert_eq!(state.next_wake(now), now + PREFIX_TIMEOUT);
        state.reports.expire(now + PREFIX_TIMEOUT);
        assert_eq!(state.reports.ready.len(), 1);
        assert_eq!(state.next_wake(now), now + QUERY_INTERVAL);

        state.cache_query_at = Some(now + Duration::from_millis(100));
        assert_eq!(state.next_wake(now), now + Duration::from_millis(100));
    }

    fn key(ch: char, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(ch), modifiers))
    }

    fn escape() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
    }

    fn press(ch: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE))
    }

    fn release(ch: char, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            modifiers,
            KeyEventKind::Release,
        ))
    }

    /// The guard and the ownership tests read the process-global kitty-push
    /// flag, so only one may run at a time; they share the ownership lock.
    fn guard_test_lock() -> std::sync::MutexGuard<'static, ()> {
        super::super::TERMINAL_OWNERSHIP_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Enable the guard and feed `bytes` as one burst of plain character
    /// presses, the events crossterm emits for a report tail whose escape
    /// head was consumed by an earlier event.
    fn feed_guard_split_tail(
        guard: &mut CsiTailGuard,
        head: Event,
        tail: &[u8],
        now: Instant,
    ) -> Vec<Event> {
        fn extend(delivered: &mut Vec<Event>, outcome: GuardOutcome) {
            if let GuardOutcome::Pass(events) = outcome {
                delivered.extend(events);
            }
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let mut delivered = Vec::new();
        let mut at = now;
        let mut outcome = guard.push(head, at);
        for byte in tail {
            extend(&mut delivered, outcome);
            at += Duration::from_millis(1);
            outcome = guard.push(press(*byte as char), at);
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        extend(&mut delivered, outcome);
        delivered
    }

    fn collect_guard_held(guard: &mut CsiTailGuard, now: Instant) -> Vec<Event> {
        guard
            .tick_expire(now + CSI_TAIL_HOLD_TIMEOUT)
            .unwrap_or_default()
    }

    #[test]
    fn split_release_report_is_swallowed_not_leaked() {
        let _lock = guard_test_lock();
        // The literal shape from #2140: Alt+b's release report arrives as a
        // bare Escape press followed by `[98;1:3u` as insertable characters;
        // it surfaces as a Release, never a second press.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[98;1:3u", now);
        assert_eq!(delivered, vec![release('b', KeyModifiers::NONE)]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
    }

    #[test]
    fn split_ctrl_space_release_surfaces_as_release_for_hold_to_talk() {
        let _lock = guard_test_lock();
        // Ctrl+Space's split release (`ESC [32;5:3u`): the Release must reach
        // `observe_voice_key_release` so hold-to-talk recording stops.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[32;5:3u", now);
        assert_eq!(delivered, vec![release(' ', KeyModifiers::CONTROL)]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
    }

    #[test]
    fn long_release_report_with_alternate_keys_fits() {
        let _lock = guard_test_lock();
        // REPORT_ALTERNATE_KEYS: a release report can carry up to three
        // alternate-key fields, exceeding the old 16-byte cap.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[1080:1048:98;3:3u", now);
        assert_eq!(delivered, vec![release('\u{438}', KeyModifiers::ALT)]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
    }

    #[test]
    fn split_arrow_press_report_reconstructs_the_arrow() {
        let _lock = guard_test_lock();
        // A split Up-arrow press (`CSI 57419;1u`): the functional keypoint
        // must map back to the arrow, not drop.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[57419;1u", now);
        assert_eq!(
            delivered,
            vec![Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))]
        );
    }

    #[test]
    fn split_shifted_symbol_and_letter_use_the_alternate_codepoint() {
        let _lock = guard_test_lock();
        // With Shift held (REPORT_ALTERNATE_KEYS), the first alternate is
        // the shifted character: `50:64;2u` is '@' (US Shift+2) and
        // `1080:1048;2u` is U+0418 (Cyrillic I), with SHIFT dropped, like
        // crossterm's intact decoder.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[50:64;2u", now);
        assert_eq!(delivered, vec![press('@')]);
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[1080:1048;2u", now);
        assert_eq!(delivered, vec![press('\u{418}')]);
    }

    #[test]
    fn split_escape_press_then_release_presses_once() {
        let _lock = guard_test_lock();
        // A split press (`[27u`) delivers Esc; its split release
        // (`[27;1:3u`) must not deliver a second press.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27u", now);
        assert_eq!(delivered, vec![escape()]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let at = now + Duration::from_millis(9);
        let outcome = guard.push(escape(), at);
        assert!(matches!(outcome, GuardOutcome::Held));
        let mut at = at + Duration::from_millis(1);
        let mut outcome = guard.push(press('['), at);
        for ch in "27;1:3u".chars() {
            at += Duration::from_millis(1);
            outcome = guard.push(press(ch), at);
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        assert!(matches!(outcome, GuardOutcome::Drop));
        assert!(guard.held.is_empty());
    }

    #[test]
    fn escape_release_after_watch_expiry_does_not_press_twice() {
        let _lock = guard_test_lock();
        // A split press (`[27u`) delivers Esc, the Post window expires before
        // the user releases Escape, and the split release (`[27;1:3u`) must
        // not synthesize the press again.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27u", now);
        assert_eq!(delivered, vec![escape()]);
        let expired = collect_guard_held(&mut guard, now);
        assert!(expired.is_empty());
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27;1:3u", now);
        assert!(delivered.is_empty(), "late split release pressed twice");
    }

    #[test]
    fn replayed_bare_escape_release_does_not_press_twice() {
        let _lock = guard_test_lock();
        // On a fresh guard an intact `CSI 27u` press arrives as a bare Escape,
        // is held for 50 ms, and replayed when the watch expires — without
        // latching. If the user then releases Escape and that release arrives
        // split (`ESC` + `[27;1:3u`), the guard must not synthesize a second
        // press: one physical keypress, one press event. (PRRT review)
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let outcome = guard.push(escape(), now);
        assert!(matches!(outcome, GuardOutcome::Held));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let replayed = collect_guard_held(&mut guard, now);
        assert_eq!(replayed, vec![escape()], "the bare Escape replays once");
        // The late split release report: the head re-arms, the tail parses as
        // the release of the already-delivered press.
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27;1:3u", now);
        assert!(
            delivered.is_empty(),
            "split release after replay pressed twice"
        );
        // The latch cleared with the release: a fresh keypress synthesizes
        // its press again instead of being swallowed forever.
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27;1:3u", now);
        assert_eq!(delivered, vec![escape()], "next keypress must press again");
    }

    #[test]
    fn intact_escape_release_clears_the_latch_for_the_next_tap() {
        let _lock = guard_test_lock();
        // First tap: the held press replays on expiry and arms the latch, then
        // the release arrives intact (decoded by crossterm, not split). The
        // latch must clear with that release, or the next tap's split release
        // drops that tap's held press head and the tap never reaches the app.
        // (4837006853)
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let replayed = collect_guard_held(&mut guard, now);
        assert_eq!(replayed, vec![escape()], "the bare Escape replays once");
        assert!(guard.esc_press_out, "the replayed press armed the latch");
        // The intact release of that press, already decoded upstream.
        let esc_release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let outcome = guard.push(esc_release, now + Duration::from_millis(60));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        assert!(matches!(outcome, GuardOutcome::Pass(_)));
        assert!(!guard.esc_press_out, "intact release clears the latch");
        // Second tap, release split: must press like a fresh keypress.
        let delivered = feed_guard_split_tail(
            &mut guard,
            escape(),
            b"[27;1:3u",
            now + Duration::from_millis(100),
        );
        assert_eq!(
            delivered,
            vec![escape()],
            "tap after an intact release must not be swallowed"
        );
    }

    #[test]
    fn guard_deadline_pulls_the_timer_in_even_when_armed() {
        let _lock = guard_test_lock();
        let now = Instant::now();
        let mut state = RuntimeTheme {
            queries_enabled: true,
            last_query: Some(now),
            last_input: Some(now),
            ..RuntimeTheme::default()
        };
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        state.csi_guard.push(escape(), now);
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        // The guard deadline, not the query cadence, must drive the wake.
        assert_eq!(state.next_wake(now), now + CSI_TAIL_HOLD_TIMEOUT);
    }

    #[test]
    fn guard_delivered_focus_updates_the_query_cadence() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[O", now);
        let mut state = RuntimeTheme {
            queries_enabled: true,
            last_query: Some(now),
            last_input: Some(now),
            ..RuntimeTheme::default()
        };
        for event in delivered {
            push_raw_event(&mut state, event, now);
        }
        assert!(state.unfocused);
        assert_eq!(state.next_wake(now), now + UNFOCUSED_QUERY_INTERVAL);
    }

    #[test]
    fn doubled_escape_head_swallows_headless_modifier_noise() {
        let _lock = guard_test_lock();
        // `ESC ESC [;23M` in one write: crossterm emits one Escape press for
        // the doubled escape, then `[;23M` as plain characters.
        let mut guard = CsiTailGuard::default();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let now = Instant::now();
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        assert!(matches!(
            guard.push(escape(), now + Duration::from_millis(1)),
            GuardOutcome::Held
        ));
        let mut at = now + Duration::from_millis(2);
        let mut outcome = guard.push(press('['), at);
        for ch in ";23M".chars() {
            at += Duration::from_millis(1);
            outcome = guard.push(press(ch), at);
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        assert!(matches!(outcome, GuardOutcome::Drop));
        assert!(guard.held.is_empty());
    }

    #[test]
    fn focus_split_after_escape_synthesizes_focus_event() {
        let _lock = guard_test_lock();
        // `ESC [O` focus-lost split after the escape: deliver a real
        // FocusLost, then keep watching (`Post`) for the headless mouse
        // continuation that followed it in the paste (`35;49;28M`).
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let mut delivered = feed_guard_split_tail(&mut guard, escape(), b"[O", now);
        assert_eq!(delivered, vec![Event::FocusLost]);
        assert_eq!(guard.phase, CsiTailPhase::Post);
        // The headless mouse continuation follows within the burst window.
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        let mut at = now + Duration::from_millis(3);
        let mut outcome = guard.push(press('3'), at);
        for ch in "5;49;28M".chars() {
            at += Duration::from_millis(1);
            outcome = guard.push(press(ch), at);
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        match outcome {
            GuardOutcome::Drop => {}
            other => panic!("expected headless mouse tail to drop, got {other:?}"),
        }
        delivered.extend(collect_guard_held(&mut guard, at));
        assert_eq!(delivered, vec![Event::FocusLost]);
    }

    #[test]
    fn split_press_report_reconstructs_the_keypress() {
        let _lock = guard_test_lock();
        // Alt+b's press report split after the escape (`ESC [98;3u`,
        // modifier value 3 = 1 + alt bit): synthesize the Alt+b press.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[98;3u", now);
        assert_eq!(
            delivered,
            vec![Event::Key(KeyEvent::new(
                KeyCode::Char('b'),
                KeyModifiers::ALT
            ))]
        );
    }

    #[test]
    fn split_escape_release_report_synthesizes_escape_press() {
        let _lock = guard_test_lock();
        // A real Esc keypress whose split release report (`ESC [27;1:3u`)
        // replaces the held press with the reconstructed one.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[27;1:3u", now);
        assert_eq!(delivered, vec![escape()]);
    }

    #[test]
    fn split_mouse_report_reconstructs_the_click() {
        let _lock = guard_test_lock();
        // A split SGR click report (`ESC [ < 0 ; 13 ; 35 M`): crossterm
        // decodes cb 0 as a plain left-button press at cell 13;35.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        let delivered = feed_guard_split_tail(&mut guard, escape(), b"[<0;13;35M", now);
        assert_eq!(
            delivered,
            vec![Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 12,
                row: 34,
                modifiers: KeyModifiers::NONE,
            })]
        );
    }

    #[test]
    fn human_typing_after_escape_is_replayed_in_order() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        // A human presses Escape then types `x`, slower than a burst.
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        let outcome = guard.push(press('x'), now + Duration::from_millis(120));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        assert!(matches!(outcome, GuardOutcome::Pass(_)));
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            _ => unreachable!(),
        };
        assert_eq!(delivered, vec![escape(), press('x')]);
    }

    #[test]
    fn lone_escape_replays_on_expiry() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        assert!(guard.tick_expire(now).is_none());
        let replayed = guard.tick_expire(now + CSI_TAIL_HOLD_TIMEOUT).unwrap();
        assert_eq!(replayed, vec![escape()]);
        assert_eq!(guard.phase, CsiTailPhase::Idle);
    }

    #[test]
    fn expired_watch_rearms_on_a_fresh_split_head() {
        // A watch expires (a lone Escape), then a new report's split head
        // arrives: the fresh Escape must arm again, or the tail that follows it leaks.
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        let fresh = now + CSI_TAIL_HOLD_TIMEOUT + Duration::from_millis(1);
        let outcome = guard.push(escape(), fresh);
        assert!(matches!(outcome, GuardOutcome::Pass(_)));
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            _ => unreachable!(),
        };
        // The first Escape replays; the fresh one re-arms and holds.
        assert_eq!(delivered, vec![escape()]);
        assert_eq!(guard.phase, CsiTailPhase::Armed);
        // The new report's tail follows at burst pace; its release surfaces
        // as a Release event (never leaked bytes or a second press).
        let mut at = fresh + Duration::from_millis(1);
        let mut outcome = guard.push(press('['), at);
        for ch in "98;1:3u".chars() {
            at += Duration::from_millis(1);
            outcome = guard.push(press(ch), at);
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            other => panic!("expected pass, got {other:?}"),
        };
        assert_eq!(delivered, vec![release('b', KeyModifiers::NONE)]);
        assert!(guard.held.is_empty());
    }

    #[test]
    fn incomplete_tail_replays_rather_than_dropping() {
        let _lock = guard_test_lock();
        // A grammar prefix that never completes (a human typed `[1` after a
        // paste, or a truncated report): replay everything held.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        for (i, ch) in "[1".chars().enumerate() {
            let at = now + Duration::from_millis(1 + i as u64);
            assert!(matches!(guard.push(press(ch), at), GuardOutcome::Held));
        }
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let replayed = guard.tick_expire(now + Duration::from_millis(200)).unwrap();
        assert_eq!(replayed, vec![escape(), press('['), press('1')]);
    }

    #[test]
    fn split_osc_head_stands_down_to_the_report_reassembler() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        let outcome = guard.push(press(']'), now + Duration::from_millis(1));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            other => panic!("expected pass, got {other:?}"),
        };
        assert_eq!(delivered, vec![escape(), press(']')]);
        assert_eq!(guard.phase, CsiTailPhase::Idle);
    }

    #[test]
    fn guard_stays_idle_without_a_kitty_push() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let outcome = guard.push(escape(), now);
        assert!(matches!(outcome, GuardOutcome::Pass(_)));
        let outcome = guard.push(press('['), now + Duration::from_millis(1));
        assert!(matches!(outcome, GuardOutcome::Pass(_)));
        assert_eq!(guard.phase, CsiTailPhase::Idle);
    }

    #[test]
    fn pastes_and_non_key_events_pass_through_mid_watch() {
        let _lock = guard_test_lock();
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        let paste = Event::Paste("[98;1:3u".into());
        let outcome = guard.push(paste.clone(), now + Duration::from_millis(1));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            other => panic!("expected pass, got {other:?}"),
        };
        assert_eq!(delivered, vec![escape(), paste]);
    }

    #[test]
    fn slow_tail_bytes_are_not_report_noise() {
        let _lock = guard_test_lock();
        // The same tail spread over 100ms per byte is a fast human, not a
        // terminal burst: nothing may be held.
        let mut guard = CsiTailGuard::default();
        let now = Instant::now();
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(true, Ordering::Relaxed);
        assert!(matches!(guard.push(escape(), now), GuardOutcome::Held));
        let outcome = guard.push(press('['), now + Duration::from_millis(60));
        super::super::KITTY_KEYBOARD_PUSH_ACTIVE.store(false, Ordering::Relaxed);
        let delivered = match outcome {
            GuardOutcome::Pass(events) => events,
            other => panic!("expected pass, got {other:?}"),
        };
        assert_eq!(delivered, vec![escape(), press('[')]);
    }

    fn report(filter: &mut ColorReports, body: &str, bel: bool, now: Instant) {
        filter.push(key(']', KeyModifiers::ALT), now);
        for ch in body.chars() {
            filter.push(key(ch, KeyModifiers::NONE), now);
        }
        filter.push(
            if bel {
                key('g', KeyModifiers::CONTROL)
            } else {
                key('\\', KeyModifiers::ALT)
            },
            now,
        );
    }

    #[test]
    fn osc_reports_switch_both_directions_without_becoming_input() {
        let mut filter = ColorReports::default();
        let now = Instant::now();
        report(&mut filter, "11;rgb:ffff/ffff/ffff", false, now);
        assert_eq!(filter.mode.take(), Some(ThemeMode::Light));
        assert!(filter.ready.is_empty());
        report(&mut filter, "11;rgb:00/00/00", true, now);
        assert_eq!(filter.mode.take(), Some(ThemeMode::Dark));
        assert!(filter.ready.is_empty());
    }

    #[test]
    fn typing_during_a_stalled_recognized_report_reaches_the_composer() {
        let mut filter = ColorReports::default();
        let now = Instant::now();
        // The terminal stalls after a recognizable OSC 11 prefix.
        filter.push(key(']', KeyModifiers::ALT), now);
        for ch in "11;rgb:ff/".chars() {
            filter.push(key(ch, KeyModifiers::NONE), now);
        }
        assert!(filter.recognized());
        // Typing must not hand the stalled report more time: at
        // REPORT_TIMEOUT from the first held byte the report drops and the
        // later key reaches the composer instead of being held until
        // MAX_REPORT_LEN overflow discards it.
        let late = now + REPORT_TIMEOUT + Duration::from_millis(500);
        filter.push(key('x', KeyModifiers::NONE), late);
        assert_eq!(
            filter.ready.len(),
            1,
            "typing after a stalled report reaches the composer"
        );
        assert!(filter.held.is_empty());
        assert!(filter.body.is_empty());
    }

    #[test]
    fn ordinary_alt_chords_and_pastes_survive() {
        let mut filter = ColorReports::default();
        let now = Instant::now();
        let events = [
            key(']', KeyModifiers::ALT),
            key('x', KeyModifiers::NONE),
            Event::Paste("11;rgb:ff/ff/ff".into()),
        ];
        for event in &events {
            filter.push(event.clone(), now);
        }
        assert_eq!(filter.ready.into_iter().collect::<Vec<_>>(), events);
        assert_eq!(filter.mode, None);
    }

    #[test]
    fn missing_split_escape_recovers_without_losing_next_key() {
        let now = Instant::now();
        let mut filter = ColorReports {
            body: "11;rgb:".into(),
            started: Some(now),
            split_escape: true,
            ..ColorReports::default()
        };
        let input = key('x', KeyModifiers::NONE);
        filter.push(input.clone(), now);
        assert_eq!(filter.ready.into_iter().collect::<Vec<_>>(), vec![input]);
        assert_eq!(filter.mode, None);
    }

    #[test]
    fn fragmented_report_is_held_until_terminator() {
        let mut filter = ColorReports::default();
        let now = Instant::now();
        filter.push(key(']', KeyModifiers::ALT), now);
        for (i, ch) in "11;rgb:ffff/ffff/ffff".chars().enumerate() {
            filter.push(
                key(ch, KeyModifiers::NONE),
                now + Duration::from_millis(i as u64 * 10),
            );
            assert!(filter.ready.is_empty());
            assert_eq!(filter.mode, None);
        }
        filter.push(
            key('\\', KeyModifiers::ALT),
            now + Duration::from_millis(230),
        );
        assert_eq!(filter.mode, Some(ThemeMode::Light));
    }

    #[test]
    fn reassembles_split_escape_introducer_and_terminator() {
        let now = Instant::now();
        let mut filter = ColorReports {
            expecting_until: Some(now + REPORT_TIMEOUT),
            ..ColorReports::default()
        };
        let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        filter.push(escape.clone(), now);
        filter.push(
            key(']', KeyModifiers::NONE),
            now + Duration::from_millis(20),
        );
        for ch in "11;rgb:ffff/ffff/ffff".chars() {
            filter.push(key(ch, KeyModifiers::NONE), now + Duration::from_millis(40));
        }
        filter.push(escape, now + Duration::from_millis(60));
        filter.push(
            key('\\', KeyModifiers::NONE),
            now + Duration::from_millis(80),
        );
        assert_eq!(filter.mode, Some(ThemeMode::Light));
        assert!(filter.ready.is_empty());
        assert!(filter.expecting_until.is_none());
    }

    #[test]
    fn genuine_escape_is_replayed_and_is_not_delayed_outside_a_query() {
        let now = Instant::now();
        let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        let mut filter = ColorReports::default();
        filter.push(escape.clone(), now);
        assert_eq!(filter.ready.pop_front(), Some(escape.clone()));
        filter.expecting_until = Some(now + REPORT_TIMEOUT);
        filter.push(escape.clone(), now);
        filter.expire(now + PREFIX_TIMEOUT);
        assert_eq!(filter.ready.pop_front(), Some(escape.clone()));
        filter.push(escape.clone(), now);
        filter.push(
            key('x', KeyModifiers::NONE),
            now + Duration::from_millis(20),
        );
        assert_eq!(filter.ready.pop_front(), Some(escape));
        assert_eq!(filter.ready.pop_front(), Some(key('x', KeyModifiers::NONE)));
    }

    #[test]
    fn timeout_replays_unrecognized_chord_but_drops_partial_report() {
        let now = Instant::now();
        let mut filter = ColorReports::default();
        filter.push(key(']', KeyModifiers::ALT), now);
        filter.expire(now + PREFIX_TIMEOUT);
        assert_eq!(filter.ready.pop_front(), Some(key(']', KeyModifiers::ALT)));
        filter.push(key(']', KeyModifiers::ALT), now);
        for ch in "11;rgb:ff/".chars() {
            filter.push(key(ch, KeyModifiers::NONE), now);
        }
        filter.expire(now + REPORT_TIMEOUT);
        assert!(filter.ready.is_empty());
        filter.push(key('x', KeyModifiers::NONE), now + REPORT_TIMEOUT);
        assert_eq!(filter.ready.pop_front(), Some(key('x', KeyModifiers::NONE)));
    }

    #[test]
    fn validates_color_components_and_ignores_alpha() {
        assert_eq!(
            parse_background_report("11;rgba:ffff/ffff/ffff/0000"),
            Some(ThemeMode::Light)
        );
        assert_eq!(
            parse_background_report("11;rgb:f/f/f"),
            Some(ThemeMode::Light)
        );
        for body in [
            "10;rgb:ff/ff/ff",
            "11;rgb:/ff/ff",
            "11;rgb:fffff/ff/ff",
            "11;rgb:gg/ff/ff",
            "11;rgb:ff/ff",
            "11;rgb:ff/ff/ff/ff",
        ] {
            assert_eq!(parse_background_report(body), None, "{body}");
        }
    }
}

#[cfg(all(test, unix))]
#[path = "terminal_events_pty_tests.rs"]
mod pty_tests;
