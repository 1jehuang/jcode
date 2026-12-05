//! User-configured status line (`[display] status_line_command`).
//!
//! The command receives a JSON description of the session on stdin and its
//! stdout is shown, ANSI SGR colors included, as up to `status_line_max_rows`
//! rows directly under the composer. It runs as a tokio task polled from the
//! UI tick, so a slow or broken command never blocks input or rendering: a
//! timeout, spawn failure, non-zero exit or empty output shows nothing.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);
const MAX_STDOUT_BYTES: usize = 16 * 1024;
/// How long to keep reading stdout after the command itself has exited.
const STDOUT_GRACE: Duration = Duration::from_millis(200);
/// Transcript rows always kept above the status line on a short terminal.
const MIN_TRANSCRIPT_ROWS: u16 = 3;

/// The JSON document written to the command's stdin. The shared fields follow
/// Claude Code's `statusLine` input; the rest are jcode's own.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub(crate) struct StatusLinePayload {
    pub session_id: Option<String>,
    pub session_file: Option<String>,
    pub cwd: Option<String>,
    pub workspace: Workspace,
    pub jcode_home: Option<String>,
    pub provider: Option<String>,
    pub model: Option<ModelInfo>,
    pub version: &'static str,
    pub effort: Option<Effort>,
    pub context_window: Option<ContextWindow>,
    pub columns: u16,
    /// Skills loaded in this session that the client knows about, in load
    /// order: `skill_manage` load/read calls in the visible transcript, then
    /// the active `/skill`.
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub(crate) struct Workspace {
    pub current_dir: Option<String>,
    pub project_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ModelInfo {
    pub id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Effort {
    pub level: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct ContextWindow {
    pub context_window_size: Option<u64>,
    pub used_percentage: Option<f64>,
    pub remaining_percentage: Option<f64>,
}

impl ContextWindow {
    /// `None` when the window size is unknown. The percentages are null until
    /// the provider has reported usage for the current context.
    pub(crate) fn new(limit_tokens: Option<usize>, used_tokens: Option<u64>) -> Option<Self> {
        let size = limit_tokens.filter(|size| *size > 0)? as u64;
        let used = used_tokens.map(|used| {
            let percent = (used as f64 / size as f64 * 1000.0).round() / 10.0;
            percent.clamp(0.0, 100.0)
        });
        Some(Self {
            context_window_size: Some(size),
            used_percentage: used,
            remaining_percentage: used.map(|used| ((100.0 - used) * 10.0).round() / 10.0),
        })
    }
}

/// How the child process is launched, beyond its stdin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RunEnv {
    pub cwd: Option<String>,
    pub columns: u16,
    pub lines: u16,
}

/// Everything one run needs, produced lazily when a run starts.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct StatusLineInput {
    pub payload: StatusLinePayload,
    pub env: RunEnv,
}

/// What a rerun is keyed on. Any change schedules a debounced run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StatusLineTrigger {
    pub command: Option<String>,
    pub session_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub columns: u16,
    pub message_count: usize,
    pub processing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StatusLineSettings {
    pub argv: Vec<String>,
    pub timeout: Duration,
    pub max_rows: usize,
    pub refresh: Option<Duration>,
}

impl StatusLineSettings {
    pub(crate) fn from_display(display: &crate::config::DisplayConfig) -> Option<Self> {
        let command = display.status_line_command()?;
        let mut argv = match crate::terminal_launch::parse_hook_command(command) {
            Ok(argv) => argv,
            Err(err) => {
                static WARNED: AtomicBool = AtomicBool::new(false);
                if !WARNED.swap(true, Ordering::Relaxed) {
                    crate::logging::warn(&format!("Invalid status_line_command: {err}"));
                }
                return None;
            }
        };
        argv[0] = expand_home(&argv[0]);
        Some(Self {
            argv,
            timeout: display.status_line_timeout(),
            max_rows: display.status_line_max_rows(),
            refresh: display.status_line_refresh(),
        })
    }
}

fn expand_home(program: &str) -> String {
    if let Some(rest) = program.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    program.to_string()
}

struct Finished {
    argv: Vec<String>,
    session_id: Option<String>,
    stdout: Option<String>,
}

#[derive(Default)]
pub(crate) struct StatusLineState {
    rows: Vec<Line<'static>>,
    last_trigger: Option<StatusLineTrigger>,
    pending_since: Option<Instant>,
    last_started: Option<Instant>,
    in_flight: bool,
    finished: Arc<Mutex<Option<Finished>>>,
}

impl StatusLineState {
    pub(crate) fn rows(&self) -> &[Line<'static>] {
        &self.rows
    }

    /// A run is debouncing or in flight, so the UI should tick promptly
    /// to pick its result up.
    pub(crate) fn pending(&self) -> bool {
        self.in_flight || self.pending_since.is_some()
    }

    /// Advance the status line by one UI tick. Returns true when the rows
    /// changed and a redraw is needed.
    pub(crate) fn poll(
        &mut self,
        settings: Option<&StatusLineSettings>,
        trigger: StatusLineTrigger,
        now: Instant,
        input: impl FnOnce() -> StatusLineInput,
    ) -> bool {
        let Some(settings) = settings else {
            let had_rows = !self.rows.is_empty();
            *self = Self::default();
            return had_rows;
        };

        let mut changed = false;
        let finished = self
            .finished
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(finished) = finished {
            self.in_flight = false;
            if finished.session_id == trigger.session_id && finished.argv == settings.argv {
                let rows = match finished.stdout {
                    Some(stdout) => parse_rows(&stdout, settings.max_rows),
                    None => Vec::new(),
                };
                changed = rows != self.rows;
                self.rows = rows;
            }
        }

        if self.last_trigger.as_ref() != Some(&trigger) {
            if self
                .last_trigger
                .as_ref()
                .is_some_and(|last| last.session_id != trigger.session_id)
                && !self.rows.is_empty()
            {
                self.rows.clear();
                changed = true;
            }
            self.last_trigger = Some(trigger.clone());
            self.pending_since = Some(now);
        }

        let debounced = self
            .pending_since
            .is_some_and(|since| now.duration_since(since) >= DEBOUNCE);
        let due = match self.last_started {
            None => true,
            Some(started) => settings
                .refresh
                .is_some_and(|refresh| now.duration_since(started) >= refresh),
        };
        if self.in_flight || !(debounced || due) {
            return changed;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return changed;
        };

        let StatusLineInput { payload, env } = input();
        let stdin = match serde_json::to_vec(&payload) {
            Ok(stdin) => stdin,
            Err(err) => {
                crate::logging::warn(&format!("Cannot encode status line input: {err}"));
                return changed;
            }
        };
        self.in_flight = true;
        self.pending_since = None;
        self.last_started = Some(now);
        let slot = Arc::clone(&self.finished);
        let settings = settings.clone();
        let session_id = trigger.session_id;
        handle.spawn(async move {
            let stdout = run_command(&settings.argv, &stdin, &env, settings.timeout).await;
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Finished {
                argv: settings.argv,
                session_id,
                stdout,
            });
        });
        changed
    }
}

/// Skill names from `skill_manage` load/read calls, in first-load order,
/// followed by the active `/skill` if it was not loaded that way.
pub(crate) fn transcript_skills(
    messages: &[crate::tui::DisplayMessage],
    active_skill: Option<String>,
) -> Vec<String> {
    let mut skills: Vec<String> = Vec::new();
    let loaded = messages
        .iter()
        .filter_map(|message| message.tool_data.as_ref())
        .filter(|call| call.name == "skill_manage")
        .filter(|call| {
            matches!(
                call.input.get("action").and_then(|a| a.as_str()),
                Some("load" | "read")
            )
        })
        .filter_map(|call| call.input.get("name").and_then(|n| n.as_str()));
    for name in loaded.map(str::to_string).chain(active_skill) {
        if !name.is_empty() && !skills.contains(&name) {
            skills.push(name);
        }
    }
    skills
}

/// Run `argv` with `stdin`, returning its stdout when it exits 0 in time.
pub(crate) async fn run_command(
    argv: &[String],
    stdin: &[u8],
    env: &RunEnv,
    timeout: Duration,
) -> Option<String> {
    let result = match tokio::time::timeout(timeout, capture_stdout(argv, stdin, env)).await {
        Ok(result) => result,
        Err(_elapsed) => Err(anyhow::anyhow!("timed out after {timeout:?}")),
    };
    match result {
        Ok(stdout) => Some(stdout),
        Err(err) => {
            crate::logging::debug(&format!("status_line_command produced no output: {err:#}"));
            None
        }
    }
}

async fn capture_stdout(argv: &[String], stdin: &[u8], env: &RunEnv) -> anyhow::Result<String> {
    use anyhow::Context;
    use tokio::io::AsyncWriteExt;

    let (program, args) = argv.split_first().context("empty command")?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .env("JCODE_HOOKS_DISABLED", "1");
    if env.columns > 0 {
        command.env("COLUMNS", env.columns.to_string());
    }
    if env.lines > 0 {
        command.env("LINES", env.lines.to_string());
    }
    // A remote session's directory may not exist on this machine.
    if let Some(cwd) = env
        .cwd
        .as_deref()
        .filter(|cwd| std::path::Path::new(cwd).is_dir())
    {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        // Background work: without this a console child of a console-less
        // client gets a new window (a new Windows Terminal tab) per run.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot start {program}"))?;
    let _tree = process_tree::KillOnDrop::new(&child);
    if let Some(mut pipe) = child.stdin.take() {
        // A command that ignores stdin may exit before reading it.
        match pipe.write_all(stdin).await {
            Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => {
                return Err(err).context("cannot write stdin");
            }
            _ => {}
        }
    }
    let mut stdout = child.stdout.take().context("stdout not captured")?;
    let mut out = Vec::new();
    let status = {
        let read = read_capped(&mut stdout, &mut out);
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => {
                result.context("cannot read stdout")?;
                child.wait().await.context("cannot wait for exit")?
            }
            status = child.wait() => {
                let status = status.context("cannot wait for exit")?;
                // A grandchild may still hold the pipe open: use what arrived.
                if tokio::time::timeout(STDOUT_GRACE, &mut read).await.is_err() {
                    crate::logging::debug("status_line_command left stdout open after exiting");
                }
                status
            }
        }
    };
    anyhow::ensure!(status.success(), "exited with {status}");
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Read `reader` to EOF, keeping the first [`MAX_STDOUT_BYTES`] and discarding
/// the rest, so a chatty command is never cut off by a closed pipe.
async fn read_capped(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    out: &mut Vec<u8>,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;

    let mut chunk = [0u8; 4096];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        let room = MAX_STDOUT_BYTES.saturating_sub(out.len());
        out.extend_from_slice(&chunk[..read.min(room)]);
    }
}

/// Kills the command and everything it started when a run ends or times out.
mod process_tree {
    pub(super) struct KillOnDrop {
        #[cfg(unix)]
        group: Option<i32>,
        #[cfg(windows)]
        // A HANDLE stored as an integer so the run future stays `Send`.
        job: Option<isize>,
    }

    #[cfg(unix)]
    impl KillOnDrop {
        pub(super) fn new(child: &tokio::process::Child) -> Self {
            Self {
                group: child.id().map(|pid| pid as i32),
            }
        }
    }

    #[cfg(unix)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Some(group) = self.group {
                // SAFETY: plain syscall; the child leads its own process group.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
        }
    }

    #[cfg(windows)]
    impl KillOnDrop {
        pub(super) fn new(child: &tokio::process::Child) -> Self {
            Self {
                job: child
                    .raw_handle()
                    .and_then(|process| assign_to_new_job(process))
                    .map(|job| job as isize),
            }
        }
    }

    #[cfg(windows)]
    fn assign_to_new_job(
        process: std::os::windows::io::RawHandle,
    ) -> Option<windows_sys::Win32::Foundation::HANDLE> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: the job handle is owned here and closed on every failure
        // path; the info struct outlives the call that reads it.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured == 0 || AssignProcessToJobObject(job, process) == 0 {
                CloseHandle(job);
                return None;
            }
            Some(job)
        }
    }

    #[cfg(windows)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            if let Some(job) = self.job.take() {
                // SAFETY: closing the job handle this value owns; the job
                // kills every process in it on close.
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(
                        job as windows_sys::Win32::Foundation::HANDLE,
                    );
                }
            }
        }
    }
}

/// Turn command stdout into at most `max_rows` styled rows.
pub(crate) fn parse_rows(stdout: &str, max_rows: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = stdout.lines().take(max_rows).map(ansi_line).collect();
    while rows.last().is_some_and(|row| row.width() == 0) {
        rows.pop();
    }
    rows
}

/// Parse one line of text with ANSI escapes. SGR sequences become styles;
/// every other escape sequence and control character is dropped, and a tab
/// becomes a space, so one logical row stays one visual row.
pub(crate) fn ansi_line(text: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut style = Style::default();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut final_byte = None;
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            final_byte = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    if final_byte == Some('m') {
                        let next = apply_sgr(style, &params);
                        if next != style {
                            if !current.is_empty() {
                                spans.push(Span::styled(std::mem::take(&mut current), style));
                            }
                            style = next;
                        }
                    }
                }
                Some(']') => skip_string(&mut chars, true),
                // DCS, SOS, PM and APC strings end at ST only.
                Some('P' | 'X' | '^' | '_') => skip_string(&mut chars, false),
                _ => {}
            },
            '\t' => current.push(' '),
            c if c.is_control() => {}
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        spans.push(Span::styled(current, style));
    }
    Line::from(spans)
}

/// Consume a control string through its terminator: ST (`ESC \`), or BEL too
/// when `bel_ends` (OSC only).
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, bel_ends: bool) {
    while let Some(c) = chars.next() {
        if bel_ends && c == '\u{7}' {
            return;
        }
        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
            chars.next();
            return;
        }
    }
}

fn apply_sgr(mut style: Style, params: &str) -> Style {
    let codes: Vec<u16> = if params.is_empty() {
        vec![0]
    } else {
        params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => style = Style::default(),
            1 => style = style.add_modifier(Modifier::BOLD),
            2 => style = style.add_modifier(Modifier::DIM),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINED),
            7 => style = style.add_modifier(Modifier::REVERSED),
            9 => style = style.add_modifier(Modifier::CROSSED_OUT),
            22 => style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINED),
            27 => style = style.remove_modifier(Modifier::REVERSED),
            29 => style = style.remove_modifier(Modifier::CROSSED_OUT),
            code @ 30..=37 => style = style.fg(Color::Indexed((code - 30) as u8)),
            code @ 90..=97 => style = style.fg(Color::Indexed((code - 90 + 8) as u8)),
            code @ 40..=47 => style = style.bg(Color::Indexed((code - 40) as u8)),
            code @ 100..=107 => style = style.bg(Color::Indexed((code - 100 + 8) as u8)),
            39 => style.fg = None,
            49 => style.bg = None,
            code @ (38 | 48) => {
                let color = match codes.get(i + 1) {
                    Some(5) => {
                        let color = codes.get(i + 2).map(|n| Color::Indexed(*n as u8));
                        i += 2;
                        color
                    }
                    Some(2) => {
                        let rgb = (codes.get(i + 2), codes.get(i + 3), codes.get(i + 4));
                        i += 4;
                        match rgb {
                            (Some(r), Some(g), Some(b)) => {
                                Some(Color::Rgb(*r as u8, *g as u8, *b as u8))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(color) = color {
                    style = if code == 38 {
                        style.fg(color)
                    } else {
                        style.bg(color)
                    };
                }
            }
            _ => {}
        }
        i += 1;
    }
    style
}

/// Rows the layout can give the status line without squeezing the transcript
/// below [`MIN_TRANSCRIPT_ROWS`].
pub(crate) fn reserved_height(rows: usize, available: u16, other_fixed: u16) -> u16 {
    let room = available.saturating_sub(other_fixed.saturating_add(MIN_TRANSCRIPT_ROWS));
    u16::try_from(rows).unwrap_or(u16::MAX).min(room)
}

pub(crate) fn draw(frame: &mut ratatui::Frame, area: Rect, rows: &[Line<'static>], centered: bool) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = usize::from(area.width);
    let lines: Vec<Line<'static>> = rows
        .iter()
        .take(usize::from(area.height))
        .map(|row| jcode_tui_render::truncate_line_with_ellipsis_to_width(row, width))
        .collect();
    let alignment = if centered {
        Alignment::Center
    } else {
        Alignment::Left
    };
    frame.render_widget(Paragraph::new(lines).alignment(alignment), area);
}

#[cfg(test)]
#[path = "status_line_command_tests.rs"]
mod tests;
