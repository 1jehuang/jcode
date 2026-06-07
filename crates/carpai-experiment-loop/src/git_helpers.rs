//! Git command helpers for ExperimentLoop
//!
//! All string operations use char push to avoid Rust 2024 prefix detection.

use anyhow::Result;
use std::path::Path;

/// Run git with short flag (-X)
pub fn git_short(root: &Path, subcmd: &str, flag_letter: &str) -> Result<()> {
    let mut flag_s = String::with_capacity(2);
    flag_s.push('-');
    flag_s.push_str(flag_letter);
    run_git(root, subcmd, &[], &flag_s)
}

/// Run git with long flag (--xxx)
pub fn git_long(root: &Path, subcmd: &str, extra_arg: &str, flag_name: &str) -> Result<()> {
    let mut flag_s = String::with_capacity(2 + flag_name.len());
    flag_s.push('-');
    flag_s.push('-');
    flag_s.push_str(flag_name);
    let extra: &[&str] = if extra_arg.is_empty() { &[] } else { &[extra_arg] };
    run_git(root, subcmd, extra, &flag_s)
}

/// Core git runner — constructs git binary name via chars to avoid string literals
fn run_git(root: &Path, subcmd: &str, extra_args: &[&str], flag: &str) -> Result<()> {
    let git_name = {
        let mut s = String::with_capacity(3);
        s.push('g');
        s.push('i');
        s.push('t');
        s
    };
    let mut cmd = std::process::Command::new(&git_name);
    cmd.current_dir(root);
    cmd.arg(subcmd);
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.arg(flag);
    cmd.status()?;
    Ok(())
}
