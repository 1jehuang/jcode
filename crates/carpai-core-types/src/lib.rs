//! Core type definitions: config, workspace, ambient, auth, gateway
//!
//! Merged from: carpai-config-types, carpai-ambient-types, carpai-auth-types, carpai-gateway-types

pub mod ambient;
pub mod auth;
pub mod config;
pub mod gateway;

// Re-export all types at crate root for backward compatibility
pub use ambient::*;
pub use auth::*;
pub use config::*;
pub use gateway::*;
