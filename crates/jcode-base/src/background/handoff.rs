//! Carry running commands across an exec-based reload.
//!
//! `exec` keeps the PID, so a command stays our child and its pipes stay open
//! if we clear their close-on-exec flag. The old image gives up each command
//! with any half-read line, and the new image carries on under the same task
//! ID. Nothing is restarted, and no output is lost or repeated.

use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use tokio::sync::oneshot;

/// The owner only has to stop reading and hand over its descriptors.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(unix)]
type PipeFd = std::os::fd::OwnedFd;
#[cfg(not(unix))]
type PipeFd = std::convert::Infallible;

/// The read end of one output pipe, with bytes read but not yet written out.
#[derive(Debug)]
pub struct PipeHandoff {
    pub fd: PipeFd,
    pub partial: Vec<u8>,
}

/// Everything needed to keep supervising a command that is already running.
#[derive(Debug)]
pub struct CommandHandoff {
    pub pid: u32,
    /// Set only when the command exited during the reload.
    pub exit_code: Option<i32>,
    pub stdout: Option<PipeHandoff>,
    pub stderr: Option<PipeHandoff>,
    pub timeout_ms: Option<u64>,
    /// Wall clock, because a monotonic instant does not survive `exec`.
    pub deadline_unix_ms: Option<i64>,
}

/// Held by the future that supervises a command.
pub struct HandoffOffer {
    request: oneshot::Receiver<()>,
    reply: oneshot::Sender<CommandHandoff>,
    closed: bool,
}

/// Held by the manager for the same command.
pub(super) struct HandoffHandle {
    request: oneshot::Sender<()>,
    reply: oneshot::Receiver<CommandHandoff>,
}

pub(super) fn channel() -> (HandoffHandle, HandoffOffer) {
    let (request, requested) = oneshot::channel();
    let (reply, replied) = oneshot::channel();
    (
        HandoffHandle {
            request,
            reply: replied,
        },
        HandoffOffer {
            request: requested,
            reply,
            closed: false,
        },
    )
}

impl HandoffOffer {
    /// Resolves only when a reload wants the command. Cancel safe.
    pub async fn requested(&mut self) {
        if !self.closed {
            let asked = (&mut self.request).await.is_ok();
            // The receiver must not be polled again once it has resolved.
            self.closed = true;
            if asked {
                return;
            }
        }
        std::future::pending().await
    }

    /// Give the command to the manager. An error means nobody took it, and the
    /// caller still owns the process.
    pub fn accept(self, command: CommandHandoff) -> Result<(), Box<CommandHandoff>> {
        self.reply.send(command).map_err(Box::new)
    }
}

#[derive(Serialize, Deserialize)]
struct SavedPipe {
    fd: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    partial: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct SavedCommand {
    task_id: String,
    pid: u32,
    stdout: Option<SavedPipe>,
    stderr: Option<SavedPipe>,
    timeout_ms: Option<u64>,
    deadline_unix_ms: Option<i64>,
}

#[derive(Default, Serialize, Deserialize)]
struct SavedHandoff {
    commands: Vec<SavedCommand>,
    /// Commands that already write straight to their output file. They need
    /// no descriptors, only someone to notice when they finish.
    detached: Vec<String>,
}

/// A command taken over from the previous process image.
pub struct ReloadedCommand {
    pub status: TaskStatusFile,
    pub command: CommandHandoff,
}

#[derive(Default)]
pub struct ReloadedTasks {
    pub commands: Vec<ReloadedCommand>,
    pub detached: Vec<String>,
}

impl BackgroundTaskManager {
    fn handoff_path(&self) -> PathBuf {
        // Not `.json`: sweeps treat those as task status files.
        self.output_dir
            .join(format!("reload-handoff-{}", std::process::id()))
    }

    /// True for work inherited from the previous image. Its session may not
    /// have reconnected yet, so an undelivered completion must be kept.
    pub fn was_resumed(&self, task_id: &str) -> bool {
        self.resumed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(task_id)
    }

    pub(super) fn track_detached(&self, task_id: &str, running: bool) {
        let mut detached = self
            .detached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if running {
            detached.insert(task_id.to_string());
        } else {
            detached.remove(task_id);
        }
    }

    /// Give every willing command to the next process image. Only call this
    /// immediately before `exec`. Commands that cannot be handed over stay in
    /// the live map, for the caller to finalize as interrupted.
    #[cfg(unix)]
    pub(super) async fn hand_off_commands(&self) -> usize {
        use std::os::fd::{AsRawFd, IntoRawFd};

        let handles: Vec<(String, HandoffHandle)> = {
            let mut tasks = self.tasks.write().await;
            tasks
                .values_mut()
                .filter_map(|task| Some((task.task_id.clone(), task.handoff.take()?)))
                .collect()
        };
        let replies = handles.into_iter().map(|(task_id, handle)| async move {
            // A send error means the command finished first.
            if handle.request.send(()).is_err() {
                return None;
            }
            match tokio::time::timeout(HANDOFF_TIMEOUT, handle.reply).await {
                Ok(Ok(command)) => Some((task_id, command)),
                Ok(Err(_)) => None,
                Err(_) => {
                    crate::logging::warn(&format!(
                        "Background task {task_id} did not hand over its command before reload"
                    ));
                    None
                }
            }
        });
        let commands: Vec<(String, CommandHandoff)> = futures::future::join_all(replies)
            .await
            .into_iter()
            .flatten()
            .collect();
        let detached: Vec<String> = self
            .detached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect();
        if commands.is_empty() && detached.is_empty() {
            return 0;
        }

        let save = |pipe: &Option<PipeHandoff>| {
            pipe.as_ref().map(|pipe| SavedPipe {
                fd: pipe.fd.as_raw_fd(),
                partial: pipe.partial.clone(),
            })
        };
        let saved = SavedHandoff {
            commands: commands
                .iter()
                .map(|(task_id, command)| SavedCommand {
                    task_id: task_id.clone(),
                    pid: command.pid,
                    stdout: save(&command.stdout),
                    stderr: save(&command.stderr),
                    timeout_ms: command.timeout_ms,
                    deadline_unix_ms: command.deadline_unix_ms,
                })
                .collect(),
            detached,
        };
        let pipes = || {
            commands
                .iter()
                .flat_map(|(_, command)| [&command.stdout, &command.stderr])
                .flatten()
        };
        let prepared = crate::storage::write_json(&self.handoff_path(), &saved).and_then(|()| {
            pipes().try_for_each(|pipe| Ok(jcode_sys::set_cloexec(&pipe.fd, false)?))
        });
        if let Err(error) = prepared {
            crate::logging::warn(&format!(
                "Cannot keep background commands across reload: {error:#}"
            ));
            if let Err(error) = std::fs::remove_file(self.handoff_path()) {
                crate::logging::debug(&format!("No reload handoff file to remove: {error}"));
            }
            // Dropping the descriptors would leave the commands running with
            // no reader. Their tasks are about to be reported as interrupted.
            for (_, command) in &commands {
                if let Err(error) =
                    crate::platform::signal_detached_process_group(command.pid, libc::SIGKILL)
                {
                    crate::logging::debug(&format!("Command already stopped: {error}"));
                }
            }
            return 0;
        }

        let kept = commands.len();
        for (task_id, command) in commands {
            {
                let _guard = self.progress_updates.lock().await;
                let path = self.status_path_for(&task_id);
                if let Some(mut status) = self.read_status_file(&path).await {
                    // A PID on a non-detached task marks it as in transit, so
                    // no server reports it as orphaned before the new image
                    // takes it over.
                    status.pid = Some(command.pid);
                    Self::write_status_file(&path, &status).await;
                }
            }
            for pipe in [command.stdout, command.stderr].into_iter().flatten() {
                // The next image owns these numbers now.
                let _: i32 = pipe.fd.into_raw_fd();
            }
            self.tasks.write().await.remove(&task_id);
        }
        kept
    }

    #[cfg(not(unix))]
    pub(super) async fn hand_off_commands(&self) -> usize {
        0
    }

    /// Take over what the previous image left for this process, once.
    #[cfg(unix)]
    pub async fn take_reloaded_tasks(&self) -> ReloadedTasks {
        let path = self.handoff_path();
        let bytes = match fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ReloadedTasks::default();
            }
            Err(error) => {
                crate::logging::warn(&format!("Cannot read reload handoff: {error}"));
                return ReloadedTasks::default();
            }
        };
        // Descriptor numbers are only meaningful once.
        if let Err(error) = fs::remove_file(&path).await {
            crate::logging::warn(&format!("Cannot remove reload handoff: {error}"));
            return ReloadedTasks::default();
        }
        let saved: SavedHandoff = match serde_json::from_slice(&bytes) {
            Ok(saved) => saved,
            Err(error) => {
                crate::logging::warn(&format!("Cannot parse reload handoff: {error}"));
                return ReloadedTasks::default();
            }
        };

        let mut commands = Vec::new();
        for saved in saved.commands {
            let status_path = self.status_path_for(&saved.task_id);
            let Some(mut status) = self.read_status_file(&status_path).await else {
                crate::logging::warn(&format!(
                    "Reloaded task {} has no status file",
                    saved.task_id
                ));
                continue;
            };
            // Only a real child proves that this file came from our own exec
            // and not from an unrelated process that once had this PID. Never
            // touch the descriptor numbers without that proof.
            let Ok(pid @ 1..) = i32::try_from(saved.pid) else {
                crate::logging::warn("Ignoring invalid child PID in reload handoff");
                continue;
            };
            let exit_code = match jcode_sys::waitpid_nohang(pid) {
                Ok(exit) => exit.map(jcode_sys::ExitKind::shell_code),
                Err(error) => {
                    crate::logging::warn(&format!(
                        "Background task {} was not inherited: {error}",
                        saved.task_id
                    ));
                    status.pid = None;
                    Self::write_status_file(&status_path, &status).await;
                    self.finalize_orphaned_status_if_needed(status, &status_path)
                        .await;
                    continue;
                }
            };
            commands.push(ReloadedCommand {
                status,
                command: CommandHandoff {
                    pid: saved.pid,
                    exit_code,
                    stdout: saved.stdout.and_then(inherit_pipe),
                    stderr: saved.stderr.and_then(inherit_pipe),
                    timeout_ms: saved.timeout_ms,
                    deadline_unix_ms: saved.deadline_unix_ms,
                },
            });
        }
        for task_id in &saved.detached {
            self.track_detached(task_id, true);
        }
        let mut resumed: std::sync::MutexGuard<'_, HashSet<String>> = self
            .resumed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        resumed.extend(commands.iter().map(|task| task.status.task_id.clone()));
        resumed.extend(saved.detached.iter().cloned());
        drop(resumed);
        ReloadedTasks {
            commands,
            detached: saved.detached,
        }
    }

    #[cfg(not(unix))]
    pub async fn take_reloaded_tasks(&self) -> ReloadedTasks {
        ReloadedTasks::default()
    }

    /// Keep a completion until its session reconnects. See
    /// [`Self::take_reload_pending_completions`].
    pub async fn keep_completion_for_resume(&self, completed: BackgroundTaskCompleted) {
        self.persist_pending_completions(vec![completed]).await;
    }
}

/// PIDs the previous process image left in the handoff file for this
/// process, without consuming it. The inherited-children reaper uses this
/// so it does not steal the exit code of a background command the task
/// manager has not taken over yet.
pub(crate) fn load_handed_off_pids(output_dir: &Path, pid: u32) -> Vec<u32> {
    let path = output_dir.join(format!("reload-handoff-{pid}"));
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            crate::logging::warn(&format!("Cannot read reload handoff: {error}"));
            return Vec::new();
        }
    };
    let Ok(saved) = serde_json::from_slice::<SavedHandoff>(&bytes) else {
        return Vec::new();
    };
    saved
        .commands
        .into_iter()
        .map(|command| command.pid)
        .collect()
}

#[cfg(unix)]
fn inherit_pipe(saved: SavedPipe) -> Option<PipeHandoff> {
    let fd = match jcode_sys::duplicate_inherited_pipe(saved.fd) {
        Ok(fd) => fd,
        Err(error) => {
            crate::logging::warn(&format!("Cannot restore output pipe: {error}"));
            return None;
        }
    };
    // The previous image released this descriptor, the caller verified our
    // child and consumed the handoff file, and the new copy is CLOEXEC.
    jcode_sys::close_raw(saved.fd);
    Some(PipeHandoff {
        fd,
        partial: saved.partial,
    })
}

/// PIDs the previous process image handed to this one in its background
/// command handoff file for `pid`. Only used by the inherited-children
/// reaper, which runs before the background tasks take ownership, to avoid
/// stealing their exit codes.
pub(crate) fn handed_off_pids() -> Vec<u32> {
    handed_off_pids_in(&super::task_dir(), std::process::id())
}

/// [`handed_off_pids`] against an explicit task directory and receiver pid.
pub(crate) fn handed_off_pids_in(dir: &Path, pid: u32) -> Vec<u32> {
    load_handed_off_pids(dir, pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_handed_off_pids_reads_pids_without_consuming() {
        let dir =
            std::env::temp_dir().join(format!("jcode-handoff-pids-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let saved = SavedHandoff {
            commands: vec![
                SavedCommand {
                    task_id: "task1".into(),
                    pid: 111,
                    stdout: None,
                    stderr: None,
                    timeout_ms: None,
                    deadline_unix_ms: None,
                },
                SavedCommand {
                    task_id: "task2".into(),
                    pid: 222,
                    stdout: None,
                    stderr: None,
                    timeout_ms: None,
                    deadline_unix_ms: None,
                },
            ],
            detached: vec!["detached1".into()],
        };
        let path = dir.join(format!("reload-handoff-{}", std::process::id()));
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

        assert_eq!(
            load_handed_off_pids(&dir, std::process::id()),
            vec![111, 222]
        );
        // Read-only: the handoff file survives for take_reloaded_tasks.
        assert!(path.exists());

        std::fs::remove_file(&path).unwrap();
        assert!(load_handed_off_pids(&dir, std::process::id()).is_empty());
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn load_handed_off_pids_tolerates_garbage() {
        let dir =
            std::env::temp_dir().join(format!("jcode-handoff-garbage-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("reload-handoff-{}", std::process::id()));
        std::fs::write(&path, b"not json").unwrap();
        assert!(load_handed_off_pids(&dir, std::process::id()).is_empty());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
