//! Session Core — migration target for root src/session.rs (54KB)
//!
//! Phase 1C residual: This module will absorb the main Session struct,
//! its ~50 methods, and 11 sub-modules (storage_paths, replay, sharing,
//! crash, journal, memory_profile, model, persistence, render).
//!
//! Migration progress:
//! - [x] cost_tracker → session/cost_tracker.rs
//! - [x] export → session/export.rs
//! - [x] gc → session/gc.rs
//! - [x] runtime_manager (active_pids merged) → session/runtime_manager.rs
//! - [ ] storage_paths → inline
//! - [ ] replay → session/replay.rs
//! - [ ] sharing → session/sharing.rs
//! - [ ] crash → session/crash.rs
//! - [ ] journal → session/journal.rs
//! - [ ] memory_profile → session/memory_profile.rs
//! - [ ] model → session/model.rs
//! - [ ] persistence → session/persistence.rs
//! - [ ] render → session/render.rs
//! - [ ] main Session struct (~50 methods, 54KB total)
//!
//! Dependencies to resolve:
//!   root: `crate::id::{extract_session_name, new_id, new_memorable_session_id}`
//!   root: `crate::message::{ContentBlock, Message, Role}`
//!   root: `crate::storage`
//!   ext:  `carpai_session_types`
