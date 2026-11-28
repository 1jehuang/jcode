use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::process::{Command, Stdio};

const MAX_WORKSPACE_READ: u64 = 16 * 1024 * 1024;
const MAX_UNTRACKED: usize = 128;
const MUTATION_TOOLS: &[&str] = &["write", "edit", "apply_patch", "replace"];

pub(crate) struct ToolObservation {
    before: Option<String>,
    tracked_mutation: bool,
    command: Option<String>,
}

impl Turn {
    pub(crate) fn before_tool(&self, name: &str, input: &Value, paths: &[(&str, PathBuf)], call: &str) -> Result<ToolObservation> {
        let tracked_mutation = MUTATION_TOOLS.contains(&name);
        if tracked_mutation && let Some(root) = self.cwd.as_deref().and_then(repo_root) {
            let state = self.run.lock();
            for (_, path) in paths {
                let path = canonical_file_alias(path);
                for task in state.tasks.values().filter(|task| task.status.owns_files()) {
                    ensure!(!task.contract.writable.iter().any(|owned| root.join(owned) == path),
                        "Worker task '{}' owns this path. Review/integrate or release its scope before editing it directly.", task.contract.id);
                }
            }
        }
        let command = if name == "bash" { input["command"].as_str().map(str::to_owned) } else { None };
        let before = command.as_ref().and_then(|_| self.fingerprint());
        if tracked_mutation || command.is_some() {
            let mut state = self.run.lock();
            if let Some(cmd) = command.as_deref().filter(|cmd| state.gates.values().any(|gate| gate.command == *cmd)) {
                ensure!(!state.gates.values().any(|gate| gate.command == *cmd && gate.status() == "running"), "This gate is already running; use work_mode status and wait on its background task");
                for gate in state.gates.values_mut().filter(|gate| gate.command == *cmd) {
                    gate.exit = None;
                    gate.call = Some(call.into());
                    gate.foreground = true;
                    gate.stale = false;
                    gate.workspace = before.clone();
                }
                state.finished = false;
                state.blocked = false;
                state.activity = "verifying".into();
                self.run.save(&state)?;
            } else if tracked_mutation {
                state.activity = "coding".into();
            }
            drop(state);
            self.publish();
        }
        Ok(ToolObservation { before, tracked_mutation, command })
    }

    pub(crate) fn after_tool(&self, observation: ToolObservation, ctx: &ToolContext, result: &Result<ToolOutput>) {
        if !observation.tracked_mutation && observation.command.is_none() { return; }
        let mut state = self.run.lock();
        let after = observation.command.as_ref().and_then(|_| self.fingerprint());
        let changed = (observation.tracked_mutation && result.is_ok())
            || observation.before.as_ref().zip(after.as_ref()).is_some_and(|(before, after)| before != after);
        if changed { state.invalidate_gates(); }
        let mut dirty = changed;
        if let Some(command) = observation.command {
            let metadata = result.as_ref().ok().and_then(|output| output.metadata.as_ref());
            let exit = metadata.and_then(|meta| meta["exit_code"].as_i64()).and_then(|exit| i32::try_from(exit).ok());
            let task = metadata.and_then(|meta| meta["task_id"].as_str()).filter(|id| valid_id(id));
            for gate in state.gates.values_mut().filter(|gate| gate.command == command && gate.call.as_deref() == Some(ctx.tool_call_id.as_str())) {
                gate.exit = if gate.stale { None } else { exit };
                gate.foreground = false;
                gate.background = task.map(str::to_owned);
                if gate.stale && gate.background.is_none() { gate.call = None; }
                dirty = true;
            }
            if dirty { state.finished = false; }
        }
        if dirty && let Err(error) = self.run.save(&state) { crate::logging::warn(&format!("Work Mode verification evidence: {error:#}")); }
        drop(state);
        if dirty { self.publish(); }
    }

    pub(crate) fn record_gate_handoff(&self, call: &str, background: &str) {
        let mut state = self.run.lock();
        let mut changed = false;
        for gate in state.gates.values_mut().filter(|gate| gate.foreground && gate.call.as_deref() == Some(call)) {
            gate.background = Some(background.into());
            changed = true;
        }
        if changed && let Err(error) = self.run.save(&state) {
            crate::logging::warn(&format!("Work Mode verification handoff: {error:#}"));
        }
    }

    pub(super) async fn refresh_gates(&self) -> Result<()> {
        self.run.refresh_gates(&self.session, self.cwd.as_deref()).await
    }

    fn fingerprint(&self) -> Option<String> { workspace_fingerprint(self.cwd.as_deref()?).ok() }
}

impl Run {
    pub(super) async fn refresh_gates(&self, session: &str, cwd: Option<&Path>) -> Result<()> {
        let (expected, tasks) = {
            let state = self.lock();
            let expected = state.gates.values().filter_map(|gate| gate.workspace.clone()).collect::<Vec<_>>();
            let tasks = state.gates.iter().filter_map(|(id, gate)| gate.background.clone().map(|task| (id.clone(), task))).collect::<Vec<_>>();
            (expected, tasks)
        };
        if !expected.is_empty() && let Some(cwd) = cwd {
            let current = workspace_fingerprint(cwd).ok();
            let mut state = self.lock();
            if state.gates.values().filter_map(|gate| gate.workspace.as_ref()).any(|before| Some(before) != current.as_ref()) {
                state.invalidate_gates();
                self.save(&state)?;
            }
        }
        for (gate_id, task_id) in tasks {
            let manager = crate::background::global();
            let status = manager.status(&task_id).await;
            let exit = match status {
                Some(status) if status.session_id == session && status.tool_name == "bash" => {
                    match status.status {
                        crate::bus::BackgroundTaskStatus::Running => continue,
                        crate::bus::BackgroundTaskStatus::Completed => status.exit_code,
                        _ => status.exit_code.filter(|code| *code != 0),
                    }
                }
                None if manager.is_live_task(&task_id) => continue,
                _ => None,
            };
            let mut state = self.lock();
            if let Some(gate) = state.gates.get_mut(&gate_id) && gate.background.as_deref() == Some(task_id.as_str()) {
                gate.exit = if gate.stale { None } else { exit };
                if gate.stale { gate.call = None; }
                gate.foreground = false;
                gate.background = None;
                self.save(&state)?;
            }
        }
        Ok(())
    }

}

fn git(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(cwd).env("GIT_OPTIONAL_LOCKS", "0").args(["-c", "core.fsmonitor=false"]);
    command
}

fn repo_root(cwd: &Path) -> Option<PathBuf> {
    let root = git(cwd).args(["rev-parse", "--show-toplevel"]).output().ok()?;
    if !root.status.success() { return None; }
    PathBuf::from(std::str::from_utf8(&root.stdout).ok()?.trim_end()).canonicalize().ok()
}

fn canonical_file_alias(path: &Path) -> PathBuf {
    path.canonicalize().or_else(|_| {
        Ok::<_, std::io::Error>(path.parent().ok_or(std::io::ErrorKind::NotFound)?.canonicalize()?
            .join(path.file_name().ok_or(std::io::ErrorKind::NotFound)?))
    }).unwrap_or_else(|_| path.to_path_buf())
}

/// Fingerprint the HEAD/worktree delta plus untracked project files. Expensive
/// or non-Git workspaces still use editor/integration invalidation; no hash is
/// invented when the actual workspace cannot be read within the bound.
fn workspace_fingerprint(cwd: &Path) -> Result<String> {
    let root = repo_root(cwd).context("No Git worktree")?;
    let head = git(&root).args(["rev-parse", "--verify", "HEAD"]).output()?;
    let mut hasher = Sha256::new();
    if head.status.success() { hasher.update(head.stdout); }
    let mut command = git(&root);
    command.args(["diff", "--no-ext-diff", "--no-textconv", "--binary"]);
    if head.status.success() { command.arg("HEAD"); }
    let mut child = command.arg("--").stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut remaining = MAX_WORKSPACE_READ;
    let diff = child.stdout.take().context("Missing git diff output")?;
    let bytes = std::io::copy(&mut diff.take(remaining + 1), &mut DigestWriter(&mut hasher));
    if !bytes.as_ref().is_ok_and(|&bytes| bytes <= remaining) { let _ = child.kill(); }
    let status = child.wait()?;
    let bytes = bytes?;
    ensure!(status.success() && bytes <= remaining, "Git delta exceeds the verification fingerprint limit");
    remaining -= bytes;
    let list = git(&root).args(["ls-files", "-z", "--others", "--exclude-standard"]).output()?;
    ensure!(list.status.success() && list.stdout.len() <= 128 * 1024, "Untracked file list exceeds verification fingerprint limit");
    hasher.update(&list.stdout);
    for (index, raw) in list.stdout.split(|byte| *byte == 0).filter(|raw| !raw.is_empty()).enumerate() {
        ensure!(index < MAX_UNTRACKED, "Too many untracked files for bounded verification");
        let path = root.join(std::str::from_utf8(raw)?);
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            hasher.update(std::fs::read_link(path)?.as_os_str().as_encoded_bytes());
        } else if metadata.is_file() {
            ensure!(metadata.len() <= remaining, "Untracked files exceed verification fingerprint limit");
            let bytes = std::io::copy(&mut std::fs::File::open(path)?.take(remaining + 1), &mut DigestWriter(&mut hasher))?;
            ensure!(bytes <= remaining, "Untracked files exceed verification fingerprint limit");
            remaining -= bytes;
        }
        hasher.update([0]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

struct DigestWriter<'a>(&'a mut Sha256);
impl Write for DigestWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { self.0.update(buf); Ok(buf.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
