//! CarpAI Enterprise Server
//!
//! Multi-tenant AI coding assistant server with gRPC, REST, and WebSocket APIs.

pub mod config;
pub mod config_validate;
pub mod app;
pub mod grpc;
pub mod rest;
pub mod ws;
pub mod auth;
pub mod enterprise;
pub mod observability;
pub mod service;
pub mod health;
pub mod metrics;
pub mod grpc_bench;
pub mod adapters;
// parallax_pipeline.rs + parallax_worker.rs removed — replaced by adapters/ + crates/parallax-worker

pub use config::ServerConfig;
pub use app::Application;
