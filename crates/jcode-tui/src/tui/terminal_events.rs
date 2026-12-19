//! Startup and runtime terminal-background queries using the crossterm reader.
//!
//! Never run colorsaurus once an event reader exists: two stdin readers race
//! and a color report can become composer input. Crossterm 0.29 decodes OSC
//! reports as Alt+] / ordinary characters / Alt+\\ (or Ctrl+G). Intercept them
//! before *any* picker, shortcut, or composer sees them. The async reader and
//! synchronous burst drains share this filter, just like crossterm's reader.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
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

const QUERY_INTERVAL: Duration = Duration::from_secs(5);
/// Query cadence once the terminal reported FocusLost. Regaining focus queries
/// immediately, so a background pane only needs an occasional refresh. Dozens
/// of parked clients each asking the terminal every five seconds also woke the
/// terminal emulator for every one of them.
const UNFOCUSED_QUERY_INTERVAL: Duration = Duration::from_secs(60);
/// A client with no user input for this long is treated like a background
/// pane for query cadence. Focus reports alone are not enough: a terminal may
/// not send them, and a client that missed FocusLost believes it is focused
/// forever. Each query also costs a reply that wakes the input thread and the
/// event loop, which measured about one wakeup a second per parked client.
const INPUT_IDLE_AFTER: Duration = Duration::from_secs(60);
/// How often to re-check whether runtime queries became enabled (config
/// change) when nothing else needs the timer.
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
    ready: VecDeque<Event>,
    mode: Option<ThemeMode>,
    expecting_until: Option<Instant>,
    split_escape: bool,
}

impl ColorReports {
    fn recognized(&self) -> bool {
        self.body.starts_with("11;rgb:") || self.body.starts_with("11;rgba:")
    }

    /// Once the prefix is recognized, only color components can follow.
    /// Windows may discard a BEL terminator entirely, so the first event that
    /// cannot extend the color must be returned to the user, not swallowed.
    fn accepts_color_character(&self, ch: char) -> bool {
        let (rgb, count) = if let Some(rgb) = self.body.strip_prefix("11;rgb:") {
            (rgb, 3)
        } else if let Some(rgb) = self.body.strip_prefix("11;rgba:") {
            (rgb, 4)
        } else {
            return true;
        };
        let component = rgb.rsplit('/').next().unwrap_or("");
        if ch.is_ascii_hexdigit() {
            component.len() < 4
        } else {
            ch == '/'
                && !component.is_empty()
                && rgb.bytes().filter(|b| *b == b'/').count() < count - 1
        }
    }

    /// A missing terminator makes trailing hex keys ambiguous. Terminal
    /// replies normally use the same precision for every channel, so keep
    /// that complete prefix and replay any extra keys if no terminator arrives.
    /// Explicitly terminated replies may still use mixed channel widths.
    fn completed_uniform_color_len(&self) -> Option<usize> {
        let (rgb, count) = if let Some(rgb) = self.body.strip_prefix("11;rgb:") {
            (rgb, 3)
        } else {
            (self.body.strip_prefix("11;rgba:")?, 4)
        };
        let mut components = rgb.split('/');
        let width = components.next()?.len();
        if width == 0
            || !(1..count - 1).all(|_| components.next().is_some_and(|c| c.len() == width))
        {
            return None;
        }
        let last = components.next()?;
        if components.next().is_some() || last.len() < width {
            return None;
        }
        Some(self.body.len() - (last.len() - width))
    }

    fn finish_unterminated(&mut self) {
        let body_end = self
            .completed_uniform_color_len()
            .unwrap_or(self.body.len());
        if let Some(mode) = parse_background_report(&self.body[..body_end]) {
            self.mode = Some(mode);
        }
        let extra = self.body.len() - body_end;
        if extra > 0 {
            // held contains one event per ASCII body character, possibly
            // followed by a split ESC that is not part of the color body.
            let end = self.held.len() - usize::from(self.split_escape);
            self.ready.extend(self.held.drain(end - extra..end));
        }
        self.expecting_until = None;
        self.reset(false);
    }

    fn reset(&mut self, replay: bool) {
        if replay {
            self.ready.extend(self.held.drain(..));
        } else {
            self.held.clear();
        }
        self.body.clear();
        self.started = None;
        self.split_escape = false;
    }

    /// When the in-flight report (if any) must be expired.
    fn deadline(&self) -> Option<Instant> {
        let timeout = if self.recognized() {
            REPORT_TIMEOUT
        } else {
            PREFIX_TIMEOUT
        };
        self.started.map(|started| started + timeout)
    }

    fn expire(&mut self, now: Instant) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            // Replay an ordinary Alt+] chord, but never replay half a report.
            if self.recognized() {
                self.finish_unterminated();
            } else {
                self.reset(true);
            }
        }
    }

    fn push(&mut self, event: Event, now: Instant) {
        self.expire(now);
        let Event::Key(key) = &event else {
            if self.recognized() && matches!(event, Event::Paste(_)) {
                self.finish_unterminated();
            } else if !self.recognized() {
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
        // key rather than an Alt chord. Reassemble only an expected query's
        // introducer, or the terminator of a report already being consumed.
        if self.split_escape {
            let plain = key.modifiers.is_empty();
            if self.body.is_empty() && key.code == KeyCode::Char(']') && plain {
                self.split_escape = false;
                self.held.push(event);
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
                self.split_escape = false;
                self.finish_unterminated();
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
            return;
        }
        // Native Windows console input is decoded from KEY_EVENT_RECORDs,
        // not a VT byte stream. An ESC with no virtual key can disappear,
        // leaving the OSC introducer as a plain `]` (#2221, #2545). Only
        // reassemble it while a query is outstanding, so report-shaped text
        // typed at other times remains ordinary input. Non-report text is
        // replayed unchanged by the existing prefix mismatch/timeout paths.
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        let console_introducer = plain && self.expecting_until.is_some_and(|until| now < until);
        if key.code == KeyCode::Char(']')
            && (key.modifiers == KeyModifiers::ALT || console_introducer)
        {
            if self.recognized() {
                self.finish_unterminated();
            } else {
                self.reset(true);
            }
            self.started = Some(now);
            self.held.push(event);
            return;
        }
        if self.started.is_none() {
            self.ready.push_back(event);
            return;
        }
        // The same discarded ESC can turn ST into an ordinary backslash.
        // Only consume it inside a recognized report, never a user's path or
        // slash command. Waiting for ST keeps the app-side scrubber from
        // removing the body first and stranding its separately-delivered tail.
        let terminator = (key.code == KeyCode::Char('\\')
            && (key.modifiers == KeyModifiers::ALT || plain))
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
            if self.recognized() && !self.accepts_color_character(ch) {
                self.finish_unterminated();
                self.ready.push_back(event);
                return;
            }
            self.body.push(ch);
            self.held.push(event);
            let prefix = "11;rgb:".starts_with(&self.body) || "11;rgba:".starts_with(&self.body);
            if self.body.len() > MAX_REPORT_LEN || (!prefix && !self.recognized()) {
                self.reset(!self.recognized());
            }
        } else {
            if self.recognized() {
                self.finish_unterminated();
            } else {
                self.reset(true);
            }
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
    last_query: Option<Instant>,
    cache_query_at: Option<Instant>,
    /// Result of the last `runtime_queries_enabled` check, so computing the
    /// next wake does not repeat its isatty/env probes on every poll.
    queries_enabled: bool,
    /// True once the terminal reported FocusLost. Terminals without focus
    /// reporting never send it, so they keep the focused cadence.
    unfocused: bool,
    /// When the last user event was delivered. Color reports never count.
    last_input: Option<Instant>,
}

impl RuntimeTheme {
    fn push_event(&mut self, event: Event) {
        let now = Instant::now();
        self.note_focus(&event);
        if event == Event::FocusGained {
            query_if_due(self, now, true);
        }
        self.reports.push(event, now);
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
    /// the tmux cache, or send the next periodic query. An idle client used to
    /// tick every 250ms forever just in case one of these was pending.
    fn next_wake(&self, now: Instant) -> Instant {
        let mut at = now + DISABLED_RECHECK_INTERVAL;
        if let Some(deadline) = self.reports.deadline() {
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
        // tmux caches ordinary OSC 11 replies at attachment. Ask the outer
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
        // tmux consumes outer-terminal color replies to update its cache.
        // Read that refreshed cache on the next timer tick, without blocking
        // the input stream or competing for stdin.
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
        // Reuse the existing resize invalidation/redraw path without inventing
        // a keypress or changing focus state. The actual dimensions stay intact.
        if let Ok((width, height)) = crossterm::terminal::size() {
            return Some(Event::Resize(width, height));
        }
    }
    let event = state.reports.ready.pop_front()?;
    state.note_input(&event, Instant::now());
    Some(event)
}

/// Nonblocking burst drain with the same report filter as [`EventStream`].
/// Returning None means there is currently no user event, even if report bytes
/// were consumed. The async reader will deliver any remaining report/replay.
pub(super) fn try_read() -> io::Result<Option<Event>> {
    let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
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

    /// Arm the timer for the next instant it has work. `fired` re-arms
    /// unconditionally. Otherwise the timer only moves earlier (a report just
    /// started being held), so an armed deadline is not reset on every poll.
    fn rearm(&mut self, state: &RuntimeTheme, fired: bool, cx: &mut Context<'_>) {
        let now = Instant::now();
        let want = state.next_wake(now);
        if !fired && want >= self.armed {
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
                other => return other,
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

impl Stream for EventStream {
    type Item = io::Result<Event>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let mut state = runtime().lock().unwrap_or_else(|error| error.into_inner());
        // Poll the timer first so a continuously-ready stream of input cannot
        // starve a theme refresh. It only writes a tiny query every five seconds.
        let fired = this.tick.as_mut().poll(cx).is_ready();
        if fired {
            let now = Instant::now();
            state.reports.expire(now);
            query_if_due(&mut state, now, false);
        }
        let result = this.poll_events(&mut state, cx);
        // Arm after draining input: a report that just started being held needs
        // its expiry timer, and a query just sent moves the next one out.
        this.rearm(&state, fired, cx);
        result
    }
}

#[cfg(test)]
mod tests {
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
        // An Alt+] chord is held as a possible report prefix and must be
        // replayed after PREFIX_TIMEOUT even if no further input arrives.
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

#[cfg(test)]
#[path = "terminal_events_windows_tests.rs"]
mod windows_tests;
