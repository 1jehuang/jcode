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
pub mod parallax_worker;
pub mod parallax_pipeline;

pub use config::ServerConfig;
pub use app::Application;
