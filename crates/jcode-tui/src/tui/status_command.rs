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
    /// `dim`, `accent`, `success`, `warning` or `error`. Anything else is plain.
    pub tone: String,
    /// Slash command to run when clicked.
    pub submit: Option<String>,
    /// Text to put on the clipboard when clicked.
    pub copy: Option<String>,
    /// Id written back to the process when clicked.
    pub click: Option<String>,
    /// Pushes the items after it to the right edge. Its other fields are unused.
    pub fill: bool,
}

impl Item {
    fn is_clickable(&self) -> bool {
        self.submit.is_some() || self.copy.is_some() || self.click.is_some()
    }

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

/// Items of one row with the column and text each gets at `width`. Items after
/// a `fill` keep their space, so buttons on the right survive a narrow window.
fn place(row: &[Item], width: usize) -> Vec<(usize, String, &Item)> {
    let split = row.iter().position(|i| i.fill).unwrap_or(row.len());
    let (left, right) = row.split_at(split);
    let widths: Vec<usize> = right
        .iter()
        .filter(|i| !i.fill)
        .map(|i| i.text.width())
        .collect();
    let right_width = widths.iter().sum::<usize>() + GAP * widths.len().saturating_sub(1);
    let right_start = width.saturating_sub(right_width);
    let left_end = if widths.is_empty() {
        width
    } else {
        right_start.saturating_sub(GAP)
    };

    let mut placed = Vec::new();
    for (items, mut x, end) in [(left, 0, left_end), (right, right_start, width)] {
        for item in items.iter().filter(|i| !i.fill) {
            if x >= end {
                break;
            }
            let line = Line::from(item.text.clone());
            let text =
                jcode_tui_render::truncate_line_with_ellipsis_to_width(&line, end - x).to_string();
            let next = x + text.width() + GAP;
            placed.push((x, text, item));
            x = next;
        }
    }
    placed
}

pub(crate) fn lines(rows: &[Row], width: u16) -> Vec<Line<'static>> {
    rows.iter()
        .map(|row| {
            let mut spans = Vec::new();
            let mut at = 0;
            for (x, text, item) in place(row, width as usize) {
                spans.push(Span::raw(" ".repeat(x - at)));
                at = x + text.width();
                spans.push(Span::styled(text, item.style()));
            }
            Line::from(spans)
        })
        .collect()
}

/// The clickable item at a cell relative to the top left of the drawn rows.
fn item_at(rows: &[Row], width: u16, column: u16, row: u16) -> Option<&Item> {
    let column = column as usize;
    place(rows.get(row as usize)?, width as usize)
        .into_iter()
        .find(|(x, text, _)| (*x..x + text.width()).contains(&column))
        .map(|(_, _, item)| item)
        .filter(|item| item.is_clickable())
}

static AREA: std::sync::Mutex<Option<Rect>> = std::sync::Mutex::new(None);

pub(crate) fn record_area(area: Rect) {
    if !super::ui::secondary_render_active()
        && let Ok(mut current) = AREA.lock()
    {
        *current = (area.height > 0).then_some(area);
    }
}

pub(crate) fn clicked(rows: &[Row], column: u16, row: u16) -> Option<Item> {
    let Ok(area) = AREA.lock() else {
        return None;
    };
    let area = (*area)?;
    area.contains(Position::new(column, row))
        .then(|| item_at(rows, area.width, column - area.x, row - area.y))
        .flatten()
        .cloned()
}

struct Process {
    command: String,
    session: String,
    cwd: Option<String>,
    rows: watch::Receiver<Vec<Row>>,
    clicks: mpsc::UnboundedSender<String>,
}

#[derive(Default)]
pub(crate) struct Poller {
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
        let (Some(command), Some(session)) = (command, session) else {
            self.process = None;
            self.next_start = None;
            return !std::mem::take(&mut self.rows).is_empty();
        };
        let mut changed = false;
        if let Some(process) = &mut self.process {
            if process.command != command
                || process.session != session
                || process.cwd.as_deref() != cwd
            {
                // Another session's numbers must not linger while the new process starts.
                changed = !std::mem::take(&mut self.rows).is_empty();
                self.process = None;
                self.next_start = None;
            } else {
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
        }
        let now = Instant::now();
        if self.process.is_none()
            && self.next_start.is_none_or(|next| now >= next)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            self.next_start = Some(now + RETRY_INTERVAL);
            let (sender, rows) = watch::channel(Vec::new());
            let (clicks, clicked) = mpsc::unbounded_channel();
            let process = Process {
                command: command.to_owned(),
                session: session.to_owned(),
                cwd: cwd.map(str::to_owned),
                rows,
                clicks,
            };
            match spawn(&process) {
                Ok(child) => {
                    runtime.spawn(async move {
                        if let Err(error) = stream(child, sender, clicked).await {
                            crate::logging::warn(&format!("Status command failed: {error:#}"));
                        }
                    });
                    self.process = Some(process);
                }
                Err(error) => {
                    crate::logging::warn(&format!("Status command did not start: {error:#}"));
                }
            }
        }
        changed
    }
}

fn spawn(process: &Process) -> anyhow::Result<tokio::process::Child> {
    use crate::terminal_launch::{expand_home, parse_hook_command};
    let parts = parse_hook_command(&process.command)?;
    let mut command = jcode_env::tokio_command(expand_home(&parts[0]));
    command
        .args(&parts[1..])
        .env("JCODE_STATUS_SESSION_ID", &process.session)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = process.cwd.as_deref()
        && std::path::Path::new(cwd).is_dir()
    {
        command.current_dir(cwd);
    }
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
