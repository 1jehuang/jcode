//! Platform layer for jcode.
//!
//! Every raw OS call that needs `unsafe` belongs in this crate, behind a safe
//! function whose `// SAFETY:` comment explains why callers cannot misuse it.
//! Other crates should depend on these wrappers and deny `unsafe_code`.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub mod windows;
#[cfg(target_os = "macos")]
pub mod macos_frameworks;
