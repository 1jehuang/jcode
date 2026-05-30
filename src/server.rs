//! Server module — enterprise server startup and management
//!
//! The main server binary is at `src/bin/carpai-server.rs`.
//! Enterprise server crate is at `crates/carpai-server/`.

/// Server version information
pub const CARPAI_SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Placeholder for server module — server implementation is in `crates/carpai-server/`
pub fn server_info() -> String {
    format!("CarpAI Enterprise Server v{}", CARPAI_SERVER_VERSION)
}
