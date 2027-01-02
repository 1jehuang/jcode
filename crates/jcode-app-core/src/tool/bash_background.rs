//! Supervision of background Bash commands, including across a server reload.
//!
//! One loop owns a command from start to exit. When the server reloads, the
//! loop hands its process and pipes to the next image, which runs the same
//! loop again. See `jcode_base::background::handoff`.

use super::*;
use crate::background::{BackgroundTaskManager, HandoffOffer};
#[cfg(unix)]
use crate::background::{CommandHandoff, PipeHandoff, ReloadedCommand};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::time::Instant;

#[cfg(unix)]
type Stdout = tokio::net::unix::pipe::Receiver;
#[cfg(unix)]
type Stderr = tokio::net::unix::pipe::Receiver;
#[cfg(not(unix))]
type Stdout = tokio::process::ChildStdout;
#[cfg(not(unix))]
type Stderr = tokio::process::ChildStderr;

/// A line reader whose unfinished line can be taken out and carried over.
struct Lines<R> {
    pipe: R,
    buffer: Vec<u8>,
    /// Bytes already known to hold no newline.
    scanned: usize,
}

impl<R: AsyncRead + Unpin> Lines<R> {
    fn new(pipe: R, buffer: Vec<u8>) -> Self {
        Self {
            pipe,
            buffer,
            scanned: 0,
        }
    }

    /// Cancel safe: a partial line stays in the buffer. Bytes that are not
    /// UTF-8 are replaced rather than ending the output early.
    async fn next(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(found) = self.buffer[self.scanned..].iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=self.scanned + found).collect();
                self.scanned = 0;
                let line = &line[..line.len() - 1];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                return Ok(Some(String::from_utf8_lossy(line).into_owned()));
            }
            self.scanned = self.buffer.len();
            if self.pipe.read_buf(&mut self.buffer).await? == 0 {
                self.scanned = 0;
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.buffer);
                return Ok(Some(String::from_utf8_lossy(&rest).into_owned()));
            }
        }
    }
}

async fn next_line<R: AsyncRead + Unpin>(lines: &mut Option<Lines<R>>) -> Option<String> {
    let Some(reader) = lines else {
        return std::future::pending().await;
    };
    let line = match reader.next().await {
        Ok(line) => line,
        Err(error) => {
            crate::logging::warn(&format!("Background command output ended early: {error}"));
            None
        }
    };
    if line.is_none() {
        *lines = None;
    }
    line
}

enum Process {
    Started(Child),
    #[cfg(unix)]
    Inherited(InheritedChild),
}

/// Started by the previous process image. Still our child, but unknown to
/// Tokio, so we poll for its exit and must collect it ourselves.
#[cfg(unix)]
struct InheritedChild {
    pid: u32,
    exit_code: Option<i32>,
    /// False once the exit was collected or the next image will collect it.
    ours: bool,
}

#[cfg(unix)]
impl InheritedChild {
    fn try_wait(&mut self) -> Result<bool> {
        if self.ours {
            self.exit_code = crate::platform::try_reap_child_process(self.pid)?;
            self.ours = self.exit_code.is_none() && crate::platform::is_process_running(self.pid);
        }
        Ok(!self.ours)
    }
}

#[cfg(unix)]
impl Drop for InheritedChild {
    fn drop(&mut self) {
        if !self.ours {
            return;
        }
        // Cancelled. The group is being killed, but would stay a zombie.
        let pid = self.pid;
        let reaper = std::thread::Builder::new()
            .name("jcode-inherited-child".into())
            .spawn(move || {
                for _ in 0..200 {
                    if !matches!(crate::platform::try_reap_child_process(pid), Ok(None)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        if let Err(error) = reaper {
            crate::logging::warn(&format!("Cannot collect cancelled command: {error}"));
        }
    }
}

impl Process {
    fn id(&self) -> Option<u32> {
        match self {
            Self::Started(child) => child.id(),
            #[cfg(unix)]
            Self::Inherited(child) => child.ours.then_some(child.pid),
        }
    }

    /// Cancel safe.
    async fn wait(&mut self) -> Result<Option<i32>> {
        match self {
            Self::Started(child) => Ok(child.wait().await?.code()),
            #[cfg(unix)]
            Self::Inherited(child) => {
                let mut pause = Duration::from_millis(20);
                while !child.try_wait()? {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(Duration::from_secs(1));
                }
                Ok(child.exit_code)
            }
        }
    }

    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.id() {
            if let Err(error) = crate::platform::signal_detached_process_group(pid, libc::SIGKILL) {
                crate::logging::warn(&format!("Background process group kill failed: {error}"));
            }
        }
        #[cfg(not(unix))]
        {
            let Self::Started(child) = self;
            if let Err(error) = child.start_kill() {
                crate::logging::warn(&format!("Background child kill failed: {error}"));
            }
        }
    }
}

struct Deadline {
    timeout_ms: u64,
    at: Instant,
}

enum Event {
    Output(Option<String>, bool),
    Exited(Result<Option<i32>>),
    TimedOut(u64),
    Reload,
}

struct Supervisor {
    process: Process,
    stdout: Option<Lines<Stdout>>,
    stderr: Option<Lines<Stderr>>,
    deadline: Option<Deadline>,
    output_path: std::path::PathBuf,
    file: tokio::fs::File,
    offer: Option<HandoffOffer>,
}

pub(super) async fn start(
    mut cmd: TokioCommand,
    output_path: std::path::PathBuf,
    timeout_ms: Option<u64>,
    offer: HandoffOffer,
) -> Result<TaskResult> {
    cmd.kill_on_drop(true);
    configure_background_command_stdio(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to spawn command: {}", e))?;
    #[cfg(unix)]
    let guard = ProcessGroupKillGuard::new(child.id());
    let file = tokio::fs::File::create(&output_path)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to create output file: {}", e))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    #[cfg(unix)]
    let (stdout, stderr) = (
        stdout
            .map(|pipe| pipe.into_owned_fd().and_then(Stdout::from_owned_fd))
            .transpose()?,
        stderr
            .map(|pipe| pipe.into_owned_fd().and_then(Stderr::from_owned_fd))
            .transpose()?,
    );
    let supervisor = Supervisor {
        process: Process::Started(child),
        stdout: stdout.map(|pipe| Lines::new(pipe, Vec::new())),
        stderr: stderr.map(|pipe| Lines::new(pipe, Vec::new())),
        deadline: timeout_ms.map(|timeout_ms| Deadline {
            timeout_ms,
            at: Instant::now() + Duration::from_millis(timeout_ms),
        }),
        output_path,
        file,
        offer: Some(offer),
    };
    supervisor
        .run(
            #[cfg(unix)]
            guard,
        )
        .await
}

#[cfg(unix)]
async fn resume(
    command: CommandHandoff,
    child: InheritedChild,
    guard: ProcessGroupKillGuard,
    output_path: std::path::PathBuf,
    offer: HandoffOffer,
) -> Result<TaskResult> {
    let file = tokio::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&output_path)
        .await?;
    let reader = |pipe: Option<PipeHandoff>| {
        pipe.map(|pipe| Stdout::from_owned_fd(pipe.fd).map(|fd| Lines::new(fd, pipe.partial)))
            .transpose()
    };
    let deadline = command
        .timeout_ms
        .zip(command.deadline_unix_ms)
        .map(|(timeout_ms, at)| {
            let left = at.saturating_sub(Utc::now().timestamp_millis()).max(0);
            Deadline {
                timeout_ms,
                at: Instant::now() + Duration::from_millis(left.unsigned_abs()),
            }
        });
    Supervisor {
        process: Process::Inherited(child),
        stdout: reader(command.stdout)?,
        stderr: reader(command.stderr)?,
        deadline,
        output_path,
        file,
        offer: Some(offer),
    }
    .run(guard)
    .await
}

impl Supervisor {
    async fn next_event(&mut self) -> Event {
        let draining = self.stdout.is_some() || self.stderr.is_some();
        tokio::select! {
            timeout_ms = async {
                let Some(deadline) = &self.deadline else { return std::future::pending().await; };
                tokio::time::sleep_until(deadline.at).await;
                deadline.timeout_ms
            } => Event::TimedOut(timeout_ms),
            () = async {
                match self.offer.as_mut() {
                    Some(offer) => offer.requested().await,
                    None => std::future::pending().await,
                }
            } => Event::Reload,
            line = next_line(&mut self.stdout) => Event::Output(line, false),
            line = next_line(&mut self.stderr) => Event::Output(line, true),
            // Report the exit only after the last output line.
            exit = self.process.wait(), if !draining => Event::Exited(exit),
        }
    }

    async fn run(mut self, #[cfg(unix)] mut guard: ProcessGroupKillGuard) -> Result<TaskResult> {
        let exit_code = loop {
            match self.next_event().await {
                Event::Output(Some(line), stderr) => {
                    handle_background_output_line(&self.output_path, &mut self.file, &line, stderr)
                        .await;
                }
                Event::Output(None, _) => {}
                Event::Exited(exit) => break exit?,
                Event::TimedOut(timeout_ms) => {
                    self.process.kill();
                    self.process.wait().await?;
                    #[cfg(unix)]
                    guard.disarm();
                    let msg = timeout_message(timeout_ms);
                    self.write(&format!("\n--- {msg} ---\n")).await;
                    return Ok(TaskResult::failed(Some(124), msg));
                }
                Event::Reload => {
                    let Some(offer) = self.offer.take() else {
                        continue;
                    };
                    #[cfg(unix)]
                    if let Some(pid) = self.process.id() {
                        return self.hand_off(pid, offer, guard).await;
                    }
                    // Already exited, so finishing here is quicker.
                    drop(offer);
                }
            }
        };
        #[cfg(unix)]
        guard.disarm();
        self.write(&format!(
            "\n--- Command finished with exit code: {} ---\n",
            exit_code.unwrap_or(-1)
        ))
        .await;
        Ok(if exit_code == Some(0) {
            TaskResult::completed(exit_code)
        } else {
            TaskResult::failed(
                exit_code,
                format!("Command exited with code {}", exit_code.unwrap_or(-1)),
            )
        })
    }

    async fn write(&mut self, text: &str) {
        let written = match self.file.write_all(text.as_bytes()).await {
            Ok(()) => self.file.flush().await,
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            crate::logging::warn(&format!("Cannot write background output: {error}"));
        }
    }

    #[cfg(unix)]
    async fn hand_off(
        mut self,
        pid: u32,
        offer: HandoffOffer,
        mut guard: ProcessGroupKillGuard,
    ) -> Result<TaskResult> {
        self.file.flush().await?;
        let release = |lines: Option<Lines<Stdout>>| {
            lines
                .map(|lines| {
                    lines.pipe.into_nonblocking_fd().map(|fd| PipeHandoff {
                        fd,
                        partial: lines.buffer,
                    })
                })
                .transpose()
        };
        let command = CommandHandoff {
            pid,
            exit_code: None,
            stdout: release(self.stdout.take())?,
            stderr: release(self.stderr.take())?,
            timeout_ms: self.deadline.as_ref().map(|deadline| deadline.timeout_ms),
            deadline_unix_ms: self.deadline.as_ref().map(|deadline| {
                let left = deadline.at.saturating_duration_since(Instant::now());
                Utc::now()
                    .timestamp_millis()
                    .saturating_add(i64::try_from(left.as_millis()).unwrap_or(i64::MAX))
            }),
        };
        if offer.accept(command).is_err() {
            // The guard stops the command, whose output nobody can read now.
            anyhow::bail!("Interrupted by server reload: the command could not be handed over");
        }
        guard.disarm();
        match self.process {
            // Dropping it would kill the command, or let Tokio collect the
            // exit code that the next process image needs.
            Process::Started(child) => std::mem::forget(child),
            Process::Inherited(mut child) => child.ours = false,
        }
        // The task is still running. This image has nothing more to say.
        std::future::pending().await
    }
}

/// Take over commands that the previous process image left running. Returns
/// how many were found.
pub(crate) async fn resume_after_reload(manager: &BackgroundTaskManager) -> usize {
    let tasks = manager.take_reloaded_tasks().await;
    let found = tasks.commands.len() + tasks.detached.len();
    #[cfg(unix)]
    {
        for ReloadedCommand { status, command } in tasks.commands {
            // Own the process before scheduling its supervisor. A cancel that
            // arrives before the first poll must still stop the command.
            let child = InheritedChild {
                pid: command.pid,
                exit_code: command.exit_code,
                ours: command.exit_code.is_none(),
            };
            let guard = ProcessGroupKillGuard::new(child.ours.then_some(child.pid));
            manager
                .resume_with_handoff(status, move |output_path, offer| {
                    resume(command, child, guard, output_path, offer)
                })
                .await;
        }
        for task_id in tasks.detached {
            let output_file = manager.output_path_for(&task_id);
            spawn_detached_progress_follower(task_id, output_file);
        }
    }
    found
}

#[cfg(all(test, unix))]
#[path = "bash_background_tests.rs"]
mod tests;
