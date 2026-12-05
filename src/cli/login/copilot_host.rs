use super::*;

pub(super) fn login_state(
    options: &LoginOptions,
    interactive: bool,
) -> Result<auth::copilot::CopilotLogin> {
    let configured = auth::copilot::CopilotEndpoints::load()?;
    let mut host = options.copilot_enterprise_url.clone();
    if host.is_none() && interactive && io::stdin().is_terminal() {
        eprintln!("\nGitHub Copilot sign-in:");
        eprintln!("  1. Public GitHub (github.com)");
        eprintln!("  2. GitHub Enterprise (your organization's hostname)");
        let default = if configured.is_enterprise() { "2" } else { "1" };
        let choice = read(&format!("Enter 1-2 [{default}]: "))?;
        match if choice.is_empty() { default } else { &choice } {
            "1" => host = Some("github.com".into()),
            "2" => {
                let entered = read(&format!(
                    "GitHub Enterprise hostname [{}]: ",
                    if configured.is_enterprise() {
                        &configured.host
                    } else {
                        "example.ghe.com"
                    }
                ))?;
                host = Some(if entered.is_empty() && configured.is_enterprise() {
                    configured.host
                } else {
                    entered
                });
            }
            _ => anyhow::bail!("Choose 1 for public GitHub or 2 for GitHub Enterprise"),
        }
    }
    auth::copilot::CopilotLogin::begin(host.as_deref())
}

fn read(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    Ok(value.trim().to_string())
}

pub(super) fn pending_snapshot(path: &Path) -> Result<(PendingScriptableLogin, Vec<u8>)> {
    let _lock = lock_pending_login(path)?;
    let bytes = std::fs::read(path)?;
    let pending = load_pending_login(path, "copilot")?;
    anyhow::ensure!(
        std::fs::read(path)? == bytes,
        "Copilot login flow changed while loading"
    );
    Ok((pending, bytes))
}

pub(super) fn commit_pending(
    path: &Path,
    pending_before: &[u8],
    login: &auth::copilot::CopilotLogin,
    token: &str,
    username: &str,
) -> Result<()> {
    let _lock = lock_pending_login(path)?;
    check_cancellation_marker(path)?;
    load_pending_login(path, "copilot")?;
    anyhow::ensure!(
        std::fs::read(path)? == pending_before,
        "This Copilot login flow was replaced; start a new login"
    );
    login.finish(token, username)?;
    clear_pending_login(path);
    Ok(())
}

#[cfg(test)]
#[path = "copilot_host_tests.rs"]
mod tests;
