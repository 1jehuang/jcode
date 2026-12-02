// Purpose: Resolve the git working directory and build the git status message for TUI commands.
use super::*;

pub(super) fn git_command_repo_dir(app: &App) -> Result<PathBuf, String> {
    if let Some(path) = active_working_dir(app) {
        if path.is_dir() {
            return Ok(path);
        }

        return Err(format!(
            "Unable to run /git: session working directory {} is not accessible from this jcode client.",
            path.display()
        ));
    }

    if app.is_remote {
        return Err(
            "Unable to run /git: the remote session does not have a working directory.".to_string(),
        );
    }

    std::env::current_dir()
        .map_err(|_| "Unable to determine a working directory for /git.".to_string())
}

pub(super) fn run_git_command(repo_dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_dir)
        .output()
        .map_err(|error| format!("Failed to run git {}: {}", args.join(" "), error))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let failure = if stderr.is_empty() {
            format!(
                "git {} exited with status {}",
                args.join(" "),
                output.status
            )
        } else {
            stderr
        };
        return Err(failure);
    }

    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string())
}

pub(super) fn build_git_status_message_for_dir(repo_dir: PathBuf) -> Result<String, String> {
    let repo_root =
        run_git_command(&repo_dir, &["rev-parse", "--show-toplevel"]).map_err(|error| {
            format!(
                "No git repository found for {}: {}",
                repo_dir.display(),
                error
            )
        })?;
    let status = run_git_command(&repo_dir, &["status", "--short", "--branch"])?;

    let repo_root_path = std::path::Path::new(&repo_root);
    let relative_dir = match repo_dir.strip_prefix(repo_root_path) {
        Ok(path) if !path.as_os_str().is_empty() => path.display().to_string(),
        // At the root, or outside it (for example through a symlink), show the
        // repository heading without a misleading relative directory.
        Ok(_) | Err(_) => ".".to_string(),
    };

    let heading = if relative_dir == "." {
        format!("/git in {}", repo_root)
    } else {
        format!("/git in {} ({})", repo_root, relative_dir)
    };

    let status_block = status
        .lines()
        .map(|line| format!("  {}", line))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!("{heading}\n\n{status_block}"))
}
