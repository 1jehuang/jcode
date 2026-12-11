use super::args::{Args, Command};
use crate::{auth::account_selectors, provider::AccountPin};
use anyhow::Result;
use std::collections::BTreeMap;

/// Local runs capture before startup waits; daemon clients resolve on their host.
pub(super) fn prepare(args: &mut Args) -> Result<BTreeMap<String, AccountPin>> {
    validate(args)?;
    let run_accounts = match &args.command {
        Some(Command::Run { accounts, .. }) => accounts.as_slice(),
        _ => &[],
    };
    if args.serverless || !matches!(args.command, Some(Command::Run { .. } | Command::Repl)) {
        return Ok(BTreeMap::new());
    }
    let mut pins = account_selectors::resolve(&args.startup_accounts)?;
    // A subcommand's choices override that provider only, preserving the other family.
    pins.extend(account_selectors::resolve(run_accounts)?);
    args.model = args
        .model
        .as_deref()
        .map(|model| account_selectors::capture_model(model, &mut pins))
        .transpose()?;
    Ok(pins)
}

pub(super) fn validate(args: &Args) -> Result<()> {
    let run_accounts = match &args.command {
        Some(Command::Run { accounts, .. }) => accounts.as_slice(),
        _ => &[],
    };
    let requested = !args.startup_accounts.is_empty() || !run_accounts.is_empty();
    anyhow::ensure!(
        !requested
            || matches!(
                args.command,
                None | Some(
                    Command::Run { .. }
                        | Command::Repl
                        | Command::Connect
                        | Command::SelfDev { .. }
                )
            ),
        "--account selects a session; use it with the interactive client, run, repl, connect, or self-dev"
    );
    anyhow::ensure!(
        !requested || !args.serverless,
        "--account selects saved accounts on a local or SSH runtime and cannot be used with --serverless"
    );
    anyhow::ensure!(
        !requested || args.resume.as_deref() != Some(""),
        "--account requires a concrete --resume session ID, not the session picker"
    );
    Ok(())
}
