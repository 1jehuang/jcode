//! Session — migrated from root src/session.rs (54KB)
//!
//! Complete Session struct with all inline sub-modules.
//! Imports rewritten from `crate::` to carpai-core paths.

use crate::id::{extract_session_name, new_id, new_memorable_session_id};
use crate::message_stub::{ContentBlock, Message, Role};
use crate::storage_stub;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
mod storage_paths;
mod replay;
mod sharing;
mod sharing_integration;
mod active_pids;
use active_pids::{active_pids_dir, register_active_pid, unregister_active_pid};
pub use active_pids::{active_session_ids, find_active_session_id_by_pid};
mod crash;
mod journal;
mod memory_profile;
mod model;
mod persistence;
mod render;
pub use crash::{
    CrashedSessionsInfo, detect_crashed_sessions, find_recent_crashed_sessions,
    find_session_by_name_or_id, recover_crashed_sessions,
};
pub use carpai_session_types::{
    EnvSnapshot, GitState, SessionImproveMode, SessionStatus, StoredCompactionState,
    StoredDisplayRole, StoredMemoryInjection, StoredMessage, StoredTokenUsage,
};
use journal::{PersistVectorMode, SessionJournalMeta, SessionPersistState};
pub use memory_profile::SessionMemoryProfileSnapshot;
use memory_profile::{
    MemoryInjectionTiming, SessionCostTracking, SessionEnvTracking, SessionMemoryProfile,
};
use model::SESSION_CONTEXT_PREFIX;
pub use model::{StoredReplayEvent, StoredReplayEventKind};
pub use render::{
    RenderBand, RenderLayout, RenderMessage, RenderMessageId, RenderMessageKind, RenderRow,
    RenderSeparator, RenderToolBlock, RenderToolState, RenderViewport,
};
pub(crate) use storage_paths::session_journal_path_from_snapshot;
pub(crate) use storage_paths::session_path_in_dir;
use storage_paths::{estimate_json_bytes, persist_vector_mode_label};
pub use storage_paths::{session_exists, session_journal_path, session_path};
pub use replay::{SessionReplayer, RecordedSession, RecordedEvent, ReplayError, ReplayExportFormat};
pub use sharing_integration::{
    SharingEvent, SharingInvite, SharingParticipant, SharingProvider, SharingRole, SharingSession,
};
