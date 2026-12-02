// Purpose: Detect Termux (Android) and patch glibc ELF interpreters for release updates.
//! Termux (Android) support for release updates: detection matching
//! scripts/install.sh and glibc ELF interpreter patching.

use anyhow::Result;
use std::path::Path;

const TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

/// Termux detection matching scripts/install.sh.
fn is_termux_env(
    termux_version: Option<&str>,
    prefix: Option<&str>,
    prefix_dir_exists: bool,
) -> bool {
    termux_version.is_some_and(|v| !v.is_empty())
        || prefix == Some(TERMUX_PREFIX)
        || prefix_dir_exists
}

/// Termux glibc loader path for the given arch, if supported.
fn termux_glibc_interpreter(os: &str, arch: &str) -> Option<String> {
    if os != "linux" {
        return None;
    }
    let loader = match arch {
        "aarch64" | "arm64" => "ld-linux-aarch64.so.1",
        "x86_64" => "ld-linux-x86-64.so.2",
        _ => return None,
    };
    Some(format!("{TERMUX_PREFIX}/glibc/lib/{loader}"))
}

pub(super) fn patch_termux_interpreter_if_needed(binary: &Path) -> Result<()> {
    if !running_on_termux() {
        return Ok(());
    }
    let Some(interpreter) = termux_glibc_interpreter(std::env::consts::OS, std::env::consts::ARCH)
    else {
        return Ok(());
    };
    if !Path::new(&interpreter).exists() {
        anyhow::bail!(
            "Termux detected but glibc loader {interpreter} is missing; run 'pkg install glibc' and retry the update"
        );
    }
    let status = std::process::Command::new("patchelf")
        .arg("--set-interpreter")
        .arg(&interpreter)
        .arg(binary)
        .status();
    match status {
        Ok(s) if s.success() => {
            crate::logging::info(&format!(
                "update: patched Termux glibc ELF interpreter: {interpreter}"
            ));
            Ok(())
        }
        Ok(s) => anyhow::bail!(
            "Failed to patch jcode ELF interpreter for Termux glibc (patchelf exited with {s}); update not applied"
        ),
        Err(e) => anyhow::bail!(
            "Termux detected but patchelf could not be run ({e}); run 'pkg install patchelf' and retry the update"
        ),
    }
}

pub(super) fn running_on_termux() -> bool {
    let termux_version = std::env::var_os("TERMUX_VERSION");
    let prefix = std::env::var_os("PREFIX");
    is_termux_env(
        termux_version.as_deref().and_then(std::ffi::OsStr::to_str),
        prefix.as_deref().and_then(std::ffi::OsStr::to_str),
        Path::new(TERMUX_PREFIX).is_dir(),
    )
}

#[cfg(test)]
#[path = "update_termux_tests.rs"]
mod tests;
