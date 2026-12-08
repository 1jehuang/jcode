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
#[cfg(unix)]
mod unix_fs;
#[cfg(unix)]
pub use unix_fs::*;
#[cfg(unix)]
mod unix_io;
#[cfg(unix)]
pub use unix_io::*;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use linux::*;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(target_os = "macos")]
pub mod macos_frameworks;
#[cfg(windows)]
pub mod windows;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_xattrs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use unix_xattrs::*;
#[cfg(target_os = "macos")]
mod macos_acl;
#[cfg(target_os = "macos")]
pub use macos_acl::*;
