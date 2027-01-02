//! Rows above the prompt supplied by the user's `[display] status_command`.
//!
//! One long-lived process per client prints the rows as JSON lines and reads
//! clicks on its own items from stdin. The contract is docs/STATUS_COMMAND.md.
//! This is optional chrome: a broken command hides its rows and nothing else.

use ratatui::prelude::*;
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{mpsc, watch};
use unicode_width::UnicodeWidthStr;

const RETRY_INTERVAL: Duration = Duration::from_secs(10);
const MAX_LINE: usize = 64 * 1024;
const MAX_ROWS: usize = 4;
const GAP: usize = 2;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Item {
    pub text: String,
    pub tone: String,
    pub submit: Option<String>,
    pub copy: Option<String>,
    pub click: Option<String>,
    pub fill: bool,
}

impl Item {
    fn style(&self) -> Style {
        let style = Style::default();
        match self.tone.as_str() {
            "dim" => style.fg(jcode_tui_style::theme::dim_color()),
            "accent" => style.fg(jcode_tui_style::theme::accent_color()),
            "success" => style.fg(jcode_tui_style::theme::success_color()),
            "warning" => style.fg(jcode_tui_style::theme::warning_color()),
            "error" => style.fg(jcode_tui_style::theme::error_color()),
            _ => style,
        }
    }
}

pub type Row = Vec<Item>;

#[derive(Deserialize)]
struct Update {
    #[serde(default)]
    rows: Vec<Row>,
}

fn parse_update(line: &[u8]) -> serde_json::Result<Vec<Row>> {
    let mut rows = serde_json::from_slice::<Update>(line)?.rows;
    rows.truncate(MAX_ROWS);
    for item in rows.iter_mut().flatten() {
        item.text.retain(|c| !c.is_control());
    }
    Ok(rows)
}

static BUTTONS: std::sync::Mutex<Vec<(Rect, Item)>> = std::sync::Mutex::new(Vec::new());

/// Draws one row per line of `area` and returns the clickable items with the
/// cells they cover. Items after a `fill` keep their space, so buttons on the
/// right survive a narrow window.
pub(crate) fn draw(frame: &mut Frame, rows: &[Row], area: Rect) -> Vec<(Rect, Item)> {
    let mut buttons = Vec::new();
    let width = area.width as usize;
    for (y, row) in (area.y..area.bottom()).zip(rows) {
        let split = row.iter().position(|i| i.fill).unwrap_or(row.len());
        let (left, right) = row.split_at(split);
        // Each right item with the gap before it.
        let reserved: usize = right
            .iter()
            .filter(|i| !i.fill)
            .map(|i| GAP + i.text.width())
            .sum();
        for (items, mut x, end) in [
            (left, 0, width.saturating_sub(reserved)),
            (right, (width + GAP).saturating_sub(reserved), width),
        ] {
            for item in items.iter().filter(|i| !i.fill) {
                if x >= end {
                    break;
                }
                let line = Line::styled(item.text.clone(), item.style());
                let line = jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, end - x);
                let shown = line.width().min(end - x);
                let cells = Rect::new(area.x + x as u16, y, shown as u16, 1);
                x += shown + GAP;
                frame.render_widget(line, cells);
                if item.submit.is_some() || item.copy.is_some() || item.click.is_some() {
                    buttons.push((cells, item.clone()));
                }
            }
        }
    }
    buttons
}

pub(crate) fn record_buttons(buttons: Vec<(Rect, Item)>) {
    if !super::ui::secondary_render_active()
        && let Ok(mut current) = BUTTONS.lock()
    {
        *current = buttons;
    }
}

pub(crate) fn clicked(column: u16, row: u16) -> Option<Item> {
    let Ok(buttons) = BUTTONS.lock() else {
        return None;
    };
    let (_, item) = buttons
        .iter()
        .find(|(cells, _)| cells.contains(Position::new(column, row)))?;
    Some(item.clone())
}

/// What the rows belong to. Outlives a process that printed once and exited.
#[derive(PartialEq)]
struct Source {
    command: String,
    session: String,
    cwd: Option<String>,
}

struct Process {
    rows: watch::Receiver<Vec<Row>>,
    clicks: mpsc::UnboundedSender<String>,
}

#[derive(Default)]
pub(crate) struct Poller {
    source: Option<Source>,
    process: Option<Process>,
    rows: Vec<Row>,
    next_start: Option<Instant>,
}

impl Poller {
    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn click(&self, id: &str) {
        let sent = self
            .process
            .as_ref()
            .is_some_and(|process| process.clicks.send(id.to_owned()).is_ok());
        if !sent {
            crate::logging::warn("Status command is not running, click dropped");
        }
    }

    /// Never waits on the process. Returns whether the rows changed.
    pub(crate) fn refresh(
        &mut self,
        command: Option<&str>,
        session: Option<&str>,
        cwd: Option<&str>,
    ) -> bool {
        let command = command.map(str::trim).filter(|command| !command.is_empty());
        let source = command.zip(session).map(|(command, session)| Source {
            command: command.to_owned(),
            session: session.to_owned(),
            cwd: cwd.map(str::to_owned),
        });
        let mut changed = false;
        if self.source != source {
            // Another session's numbers must not linger while the new process starts.
            changed = !self.rows.is_empty();
            *self = Self {
                source,
                ..Self::default()
            };
        }
        if let Some(process) = &mut self.process {
            let ended = process.rows.has_changed().is_err();
            if ended || process.rows.has_changed().unwrap_or(false) {
                // What a process printed last stays up after it exits, so
                // a one-shot script works. One that printed nothing hides.
                let rows = process.rows.borrow_and_update().clone();
                changed = rows != self.rows;
                self.rows = rows;
            }
            if ended {
                self.process = None;
            }
        }
        let now = Instant::now();
        if let Some(source) = &self.source
            && self.process.is_none()
            && self.next_start.is_none_or(|next| now >= next)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            self.next_start = Some(now + RETRY_INTERVAL);
            let (sender, rows) = watch::channel(Vec::new());
            let (clicks, clicked) = mpsc::unbounded_channel();
            match spawn(source) {
                Ok(child) => {
                    runtime.spawn(async move {
                        if let Err(error) = stream(child, sender, clicked).await {
                            crate::logging::warn(&format!("Status command failed: {error:#}"));
                        }
                    });
                    self.process = Some(Process { rows, clicks });
                }
                Err(error) => {
                    crate::logging::warn(&format!("Status command did not start: {error:#}"));
                }
            }
        }
        changed
    }
}

fn spawn(source: &Source) -> anyhow::Result<tokio::process::Child> {
    use crate::terminal_launch::{expand_home, parse_hook_command};
    let parts = parse_hook_command(&source.command)?;
    let mut command = jcode_env::tokio_command(expand_home(&parts[0]));
    command
        .args(&parts[1..])
        .env("JCODE_STATUS_SESSION_ID", &source.session)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = source.cwd.as_deref()
        && std::path::Path::new(cwd).is_dir()
    {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    command.process_group(0); // Out of the foreground: a password prompt must not read the user's keys.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    Ok(command.spawn()?)
}

async fn stream(
    mut child: tokio::process::Child,
    sender: watch::Sender<Vec<Row>>,
    mut clicks: mpsc::UnboundedReceiver<String>,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let mut stdin = child.stdin.take().context("stdin was not piped")?;
    let stdout = child.stdout.take().context("stdout was not piped")?;
    // Ends, and closes stdin, when the poller drops this process.
    tokio::spawn(async move {
        while let Some(id) = clicks.recv().await {
            let line = format!("{}\n", serde_json::json!({ "click": id }));
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
    });
    let mut reader = tokio::io::BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut limited = (&mut reader).take(MAX_LINE as u64);
        let read = tokio::select! {
            read = limited.read_until(b'\n', &mut line) => read.context("read rows")?,
            () = sender.closed() => return Ok(()),
        };
        if read == 0 {
            return Ok(());
        }
        anyhow::ensure!(read < MAX_LINE, "a line exceeds {MAX_LINE} bytes");
        match parse_update(&line) {
            Ok(rows) => {
                sender.send_replace(rows);
            }
            Err(error) => crate::logging::warn(&format!("Status command line ignored: {error}")),
        }
    }
}

#[cfg(test)]
#[path = "status_command_tests.rs"]
mod tests;
