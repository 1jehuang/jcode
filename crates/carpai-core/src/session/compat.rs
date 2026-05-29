//! Session Compatibility Bridge — incremental migration from root src/session.rs (54KB)
//!
//! Provides enough of the Session types for other carpai-core modules to compile
//! while the full 54KB migration proceeds module by module.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Session identifier — migrated from jcode_session_types
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub String);

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Session status — migrated from jcode_session_types
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Active,
    Paused,
    Archived,
    Closed,
    Crashed,
}

/// Memory injection — migrated from jcode_session_types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMemoryInjection {
    pub id: String,
    pub content: String,
    pub metadata: HashMap<String, String>,
}

/// Session structure — minimal version of the 54KB Session struct
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub status: SessionStatus,
    pub messages: Vec<super::core_types::ExportedMessage>,
    pub metadata: HashMap<String, String>,
    pub parent_id: Option<String>,
}

impl Session {
    pub fn new(id: String, title: Option<String>) -> Self {
        let now = Utc::now();
        Self {
            id,
            title,
            created_at: now,
            updated_at: now,
            status: SessionStatus::Active,
            messages: Vec::new(),
            metadata: HashMap::new(),
            parent_id: None,
        }
    }

    pub fn add_message(&mut self, role: String, content: String) -> String {
        let msg_id = uuid::Uuid::new_v4().to_string();
        self.messages.push(super::core_types::ExportedMessage {
            id: msg_id.clone(),
            role,
            content,
            timestamp: Utc::now(),
            metadata: None,
        });
        self.updated_at = Utc::now();
        msg_id
    }

    pub fn display_title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn mark_active(&mut self) {
        self.status = SessionStatus::Active;
        self.updated_at = Utc::now();
    }

    pub fn mark_closed(&mut self) {
        self.status = SessionStatus::Closed;
        self.updated_at = Utc::now();
    }

    pub fn message_count(&self) -> usize {
        self.messages.len()
    }
}

/// Stored replay event kind
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StoredReplayEventKind {
    UserMessage,
    AssistantMessage,
    ToolCall,
    ToolResult,
    SystemEvent,
}
