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
    pub(crate) fn before_tool(&self, name: &str, input: &Value, paths: &[(&str, PathBuf)]) -> Result<ToolObservation> {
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
        if tracked_mutation || command.is_some() {
            let mut state = self.run.lock();
            if command.as_ref().is_some_and(|cmd| state.gates.values().any(|gate| gate.command == *cmd)) {
                state.activity = "verifying".into();
            } else if tracked_mutation {
                state.activity = "coding".into();
            }
            drop(state);
            self.publish();
        }
        let before = command.as_ref().and_then(|_| self.fingerprint());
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
            for gate in state.gates.values_mut().filter(|gate| gate.command == command) {
                gate.exit = if changed { None } else { exit };
                gate.call = Some(ctx.tool_call_id.clone());
                gate.background = task.map(str::to_owned);
                gate.workspace = observation.before.clone();
                dirty = true;
            }
            if dirty { state.finished = false; }
        }
        if dirty && let Err(error) = self.run.save(&state) { crate::logging::warn(&format!("Work Mode verification evidence: {error:#}")); }
        drop(state);
        if dirty { self.publish(); }
    }

    pub(super) async fn refresh_gates(&self) -> Result<()> {
        let (expected, tasks) = {
            let state = self.run.lock();
            let expected = state.gates.values().filter_map(|gate| gate.workspace.clone()).collect::<Vec<_>>();
            let tasks = state.gates.iter().filter_map(|(id, gate)| gate.background.clone().map(|task| (id.clone(), task))).collect::<Vec<_>>();
            (expected, tasks)
        };
        let current = if expected.is_empty() { None } else { self.fingerprint() };
        if expected.iter().any(|before| Some(before) != current.as_ref()) {
            let mut state = self.run.lock();
            state.invalidate_gates();
            self.run.save(&state)?;
            return Ok(());
        }
        for (gate_id, task_id) in tasks {
            if let Some(status) = crate::background::global().status(&task_id).await
                && status.session_id == self.session && status.tool_name == "bash"
                && status.status != crate::bus::BackgroundTaskStatus::Running {
                let mut state = self.run.lock();
                if let Some(gate) = state.gates.get_mut(&gate_id) && gate.background.as_deref() == Some(task_id.as_str()) {
                    gate.exit = if status.status == crate::bus::BackgroundTaskStatus::Completed { status.exit_code } else { Some(status.exit_code.filter(|code| *code != 0).unwrap_or(1)) };
                    gate.background = None;
                    self.run.save(&state)?;
                }
            }
        }
        Ok(())
    }

    fn fingerprint(&self) -> Option<String> { workspace_fingerprint(self.cwd.as_deref()?).ok() }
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
