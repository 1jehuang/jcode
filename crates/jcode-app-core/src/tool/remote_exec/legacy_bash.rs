//! Compatibility with native workers that adopt a foreground Bash command at
//! ten minutes. They cannot serve `bg`, but the structured promotion names
//! the two device files written by their manager. Never run a shell to inspect
//! them, open them on the gateway, or use a replacement connection.
use super::*;
use crate::background::{BackgroundTaskEventKind, TaskStatusFile};
use crate::bus::BackgroundTaskStatus;
use crate::tool;
use tokio::time::{Duration, Instant};

const STATUS_LINES: usize = 2_048;
// Bash clips its output at 30,000 bytes before adding the exit message.
const OUTPUT_LINES: usize = 30_010;
const MAX_READ_BYTES: usize = 256 * 1024;

// Do not propagate device errors, task IDs, filenames or output in place of
// the missing receipt. These fixed explanations also survive a later bg wait.
#[derive(Clone, Copy)]
pub(super) enum Missing {
    Promotion,
    Unavailable,
    Read,
    Status,
    Output,
    Changed,
    Deadline,
}

impl Missing {
    fn hint(self) -> &'static str {
        match self {
            Self::Promotion => "No verifiable device handoff was available.",
            Self::Unavailable => "The original worker is no longer available for receipt checks.",
            Self::Read => "The device did not return a complete receipt read.",
            Self::Status => "The device task status could not be verified.",
            Self::Output => "The original command output was missing, clipped or incomplete.",
            Self::Changed => "The device task changed during the receipt check.",
            Self::Deadline => "The deadline for observing the original command expired.",
        }
    }

    pub(super) fn unknown(self) -> UnknownToolOutcome {
        UnknownToolOutcome::new(format!(
            "Bash continued on the execution device after its timeout. {} Check the original device and do not rerun the command.",
            self.hint()
        ))
    }
}

// A saved error might contain provider or worker prose. Never echo that
// content. Recognize only an entire diagnostic generated above.
pub(in crate::tool) fn receipt_hint(saved: &str) -> Option<&'static str> {
    use Missing::*;
    [
        Promotion,
        Unavailable,
        Read,
        Status,
        Output,
        Changed,
        Deadline,
    ]
    .into_iter()
    .find(|reason| reason.unknown().to_string() == saved)
    .map(Missing::hint)
}

pub(super) struct Watch {
    // The hosted Agent and its registry can be dropped between polls. This
    // task is not a registry tool, so owning the original scope has no cycle.
    registry: Registry,
    deadline: Instant,
    running: Option<oneshot::Sender<()>>,
}

/// The gateway owns delivery. A legacy device may adopt even a foreground
/// call, and would otherwise start a second turn with its private task ID.
pub(super) fn silence_device_delivery(input: &mut Value) -> Result<()> {
    if let Some(fields) = input.as_object_mut() {
        for key in ["notify", "wake"] {
            anyhow::ensure!(
                fields
                    .get(key)
                    .is_none_or(|v| v.is_boolean() || v.is_null()),
                "invalid Bash {key} flag"
            );
            fields.insert(key.into(), false.into());
        }
    }
    Ok(())
}

// The device calls execute_local without gates. Do not bypass a configured
// hook or invoke one on an internal path. Check both at Bash admission and at
// each read, including after a gateway handoff or a policy change.
fn can_read(registry: &Registry, session: &str) -> bool {
    registry.turn_allows("read")
        && registry
            .tools
            .try_read()
            .is_ok_and(|tools| tools.contains_key("read"))
        && registry.mcp_identity_for_alias("read").is_none()
        && !tool::sdk::custom(session, "read")
        && tool::creation_allows(session, "read")
        && registry.check_builtin_policy(session, "read").is_ok()
        && !crate::hooks::hook_configured("pre_tool")
        && !crate::hooks::hook_configured("post_tool")
        && !crate::hooks::hook_configured("post_tool_feedback")
        && crate::config::config().hooks.pre_tool_transform.is_none()
}

impl Watch {
    pub(super) fn permitted(registry: &Registry, session: &str) -> Option<Self> {
        if !dispatch::native(session) || !can_read(registry, session) {
            return None;
        }
        Some(Self {
            registry: registry.clone(),
            // Bound observation from admission, not from the latest poll. This
            // does not extend the initial worker RPC deadline or restart work.
            deadline: Instant::now() + Duration::from_millis(tool::bash::MAX_TERMINAL_TIMEOUT_MS),
            running: None,
        })
    }

    pub(super) fn on_running(&mut self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        self.running = Some(tx);
        rx
    }

    async fn read(
        &self,
        client: &Arc<Client>,
        session: &str,
        path: &str,
        limit: usize,
    ) -> Result<String, Missing> {
        if Instant::now() >= self.deadline {
            return Err(Missing::Deadline);
        }
        if !can_read(&self.registry, session) {
            return Err(Missing::Unavailable);
        }
        // The command has already run or may be running. An unavailable read
        // is missing evidence, not a "not run" error for the original call.
        // Keep device paths, transport details and file contents private.
        let Ok(mut read) = dispatch::submit_receipt_read(session, client, path, limit) else {
            crate::logging::debug("Cannot submit Bash receipt read on the original connection");
            return Err(Missing::Unavailable);
        };
        let Ok(Frame::Result {
            output,
            error: None,
            title: None,
            metadata: None,
            images,
            ..
        }) = read.recv(Duration::from_secs(15)).await
        else {
            crate::logging::debug("Missing or invalid Bash receipt read response");
            return Err(Missing::Read);
        };
        let missing = if limit == OUTPUT_LINES {
            Missing::Output
        } else {
            Missing::Status
        };
        if !images.is_empty() || output.len() > MAX_READ_BYTES {
            return Err(missing);
        }
        // The legacy read tool numbers every line. Reject error text, binary
        // summaries, empty files, continuation hints and incomplete responses.
        let mut text = String::new();
        for (i, line) in output
            .strip_suffix('\n')
            .ok_or(missing)?
            .split('\n')
            .enumerate()
        {
            let (number, body) = line.split_once('\t').ok_or(missing)?;
            if i >= limit || number != format!("{:>5}", i + 1) {
                return Err(missing);
            }
            // Legacy read clips long lines at a UTF-8 boundary at or just
            // before byte 2000, then appends three dots without a flag. Even
            // a 1997-byte prefix plus dots can be a truncated command result.
            if body.len() > 2000 || (body.len() == 2000 && body.ends_with("...")) {
                return Err(missing);
            }
            if i != 0 {
                text.push('\n');
            }
            text.push_str(body);
        }
        (!text.trim().is_empty()).then_some(text).ok_or(missing)
    }

    pub(super) async fn finish(
        mut self,
        request: &transport::Request,
        session: &str,
        promotion: &ToolOutput,
    ) -> Result<ToolOutput, Missing> {
        let (_, bound) = session.split_once("::").ok_or(Missing::Promotion)?;
        if !jcode_serverless::gateway::valid_session_id(bound) || !promotion.images.is_empty() {
            return Err(Missing::Promotion);
        }
        let files = promotion
            .metadata
            .as_ref()
            .and_then(Files::from_metadata)
            .ok_or(Missing::Promotion)?;
        match tokio::time::timeout_at(
            self.deadline,
            self.observe(&request.client, session, bound, files, promotion),
        )
        .await
        {
            Ok(receipt) => receipt,
            Err(_) => {
                crate::logging::debug("Legacy Bash receipt observation deadline elapsed");
                Err(Missing::Deadline)
            }
        }
    }

    async fn observe(
        &mut self,
        client: &Arc<Client>,
        session: &str,
        bound: &str,
        files: Files<'_>,
        promotion: &ToolOutput,
    ) -> Result<ToolOutput, Missing> {
        let mut owner = None;
        let mut interval = Duration::from_secs(1);
        loop {
            let json = self
                .read(client, session, files.status, STATUS_LINES)
                .await?;
            let Ok(row) = serde_json::from_str::<TaskStatusFile>(&json) else {
                crate::logging::debug("Malformed legacy Bash status file");
                return Err(Missing::Status);
            };
            // Native reverse workers substitute their bound, unscoped session
            // for tenant::session. Never accept a suffix match or a swarm alias.
            if row.task_id != files.id
                || row.session_id != bound
                || row.tool_name != "bash"
                || row.display_name.as_deref() != Some(files.name)
                || row.detached
                || row.pid.is_some()
                || row.error.is_some()
                || row.owner_pid.is_none_or(|pid| pid == 0)
            {
                return Err(Missing::Status);
            }
            let Ok(started) = chrono::DateTime::parse_from_rfc3339(&row.started_at) else {
                return Err(Missing::Status); // Cannot prove freshness or continuity of ownership.
            };
            let instance = row.owner_instance.clone().ok_or(Missing::Status)?;
            let identity = (instance, row.owner_pid, started);
            if let Some(first) = &owner {
                if first != &identity {
                    return Err(Missing::Changed);
                }
            } else {
                // A short device ID can be reused. Never claim an old record
                // left on disk when writing the new running status failed.
                if identity.0.len() != 32
                    || !identity.0.bytes().all(|b| b.is_ascii_hexdigit())
                    || started.timestamp().abs_diff(chrono::Utc::now().timestamp()) > 300
                {
                    return Err(Missing::Status);
                }
                owner = Some(identity);
            }
            match row.status {
                BackgroundTaskStatus::Running
                    if row.exit_code.is_none() && row.completed_at.is_none() =>
                {
                    if let Some(tx) = self.running.take()
                        && tx.send(()).is_err()
                    {
                        // Manual handoff can move this same observer to the manager first.
                        crate::logging::debug(
                            "Bash foreground listener already left, continuing receipt observation",
                        );
                    }
                    tokio::time::sleep(interval).await;
                    interval = (interval * 2).min(Duration::from_secs(15));
                }
                BackgroundTaskStatus::Completed if row.exit_code == Some(0) => {
                    confirmed_completion(&row).ok_or(Missing::Status)?;
                    let output = self
                        .read(client, session, files.output, OUTPUT_LINES)
                        .await?;
                    if output.len() > 32 * 1024 {
                        return Err(Missing::Output);
                    }
                    if self
                        .read(client, session, files.status, STATUS_LINES)
                        .await?
                        != json
                    {
                        return Err(Missing::Changed);
                    }
                    // v1.11.7 reports zero for the adopted *future* even when
                    // the command exits 17. Preserve its output, not that zero.
                    // As for a direct legacy result, never parse stdout as an exit.
                    let mut result = ToolOutput::new(output);
                    result.title = promotion.title.clone();
                    return Ok(result);
                }
                _ => return Err(Missing::Status),
            }
        }
    }
}

// v1.11.7 attaches exactly one buffered progress update after starting the
// adoption wrapper. The wrapper may have completed in between. Only recognize
// that specific race: the measurement predates adoption, the append follows
// completion, and the final status and its recorded progress still agree.
fn confirmed_completion(row: &TaskStatusFile) -> Option<()> {
    use BackgroundTaskEventKind::{Checkpoint, Completed, Progress};
    use chrono::DateTime;
    let (Ok(done), Ok(started)) = (
        DateTime::parse_from_rfc3339(row.completed_at.as_deref()?),
        DateTime::parse_from_rfc3339(&row.started_at),
    ) else {
        return None;
    };
    if done < started {
        return None;
    }
    let (last, earlier) = row.event_history.split_last()?;
    let terminal = if matches!(last.kind, Progress | Checkpoint) {
        let progress = last.progress.as_ref()?;
        let (terminal, _) = earlier.split_last()?;
        let (Ok(appended), Ok(recorded), Ok(measured)) = (
            DateTime::parse_from_rfc3339(&last.timestamp),
            DateTime::parse_from_rfc3339(&terminal.timestamp),
            DateTime::parse_from_rfc3339(&progress.updated_at),
        ) else {
            return None;
        };
        if last.status != Some(BackgroundTaskStatus::Running)
            || last.exit_code.is_some()
            || last.message != progress.message
            || row.progress.as_ref() != Some(progress)
            || measured > started
            || recorded < done
            || appended < recorded
        {
            return None;
        }
        terminal
    } else {
        last
    };
    (terminal.kind == Completed
        && terminal.status == Some(BackgroundTaskStatus::Completed)
        && terminal.exit_code == row.exit_code
        && terminal.message.is_none()
        && terminal.progress.is_none()
        && row
            .event_history
            .iter()
            .filter(|e| !matches!(e.kind, Progress | Checkpoint))
            .count()
            == 1)
        .then_some(())
}

struct Files<'a> {
    id: &'a str,
    name: &'a str,
    status: &'a str,
    output: &'a str,
}

impl<'a> Files<'a> {
    fn from_metadata(m: &'a Value) -> Option<Self> {
        let id = m["task_id"].as_str()?;
        let name = m["display_name"].as_str()?;
        let status = m["status_file"].as_str()?;
        let output = m["output_file"].as_str()?;
        if m["background"] != true
            || m["timeout_promoted"] != true
            || m["foreground_timeout_ms"] != BACKGROUND_COMMAND_TIMEOUT_MS
            || ["exit_code", "timed_out", "bash_outcome_unknown", "pid"]
                .iter()
                .any(|k| m.get(*k).is_some())
            || id.len() != 10
            || !id
                .bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_digit() || (i >= 6 && b.is_ascii_lowercase()))
        {
            return None;
        }
        // Accept only the manager's exact sibling pair in an absolute device
        // temp directory. No relative paths, network shares or parent traversal.
        let stem = status.strip_suffix(".status.json")?;
        if stem != output.strip_suffix(".output")?
            || stem.len() > 4096
            || stem.chars().any(char::is_control)
        {
            return None;
        }
        let (path, sep) = if let Some(path) = stem.strip_prefix('/') {
            (path, '/')
        } else if stem.as_bytes().first()?.is_ascii_alphabetic() {
            (stem.get(1..)?.strip_prefix(":\\")?, '\\')
        } else {
            return None;
        };
        let mut parts = path.rsplit(sep);
        if parts.next()? != id
            || parts.next()? != "jcode-bg-tasks"
            || parts.clone().next().is_none()
            || parts.any(|p| matches!(p, "" | "." | "..") || p.contains(['/', '\\', ':']))
        {
            return None;
        }
        Some(Self {
            id,
            name,
            status,
            output,
        })
    }
}
