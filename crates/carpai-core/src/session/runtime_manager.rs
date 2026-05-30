// TODO: This module is scaffolding — types will be aligned with carpai-internal in Phase 1C
// NOTE: This file is NOT declared in session/mod.rs and is currently orphaned.
//! Session Runtime Manager - Runtime session lifecycle management

#[allow(dead_code)]
use crate::session::core_types::{RuntimeState, SessionCostTracker};
use chrono::Utc;
use std::collections::HashMap;

/// Active session information
#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub id: String,
    pub created_at: chrono::DateTime<Utc>,
    pub last_activity: chrono::DateTime<Utc>,
    pub message_count: usize,
    pub cost_tracker: SessionCostTracker,
}

/// Session runtime manager
pub struct SessionRuntimeManager {
    sessions: HashMap<String, ActiveSession>,
    start_time: chrono::DateTime<Utc>,
}

impl SessionRuntimeManager {
    pub fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            start_time: Utc::now(),
        }
    }

    /// Create a new session
    pub fn create_session(&mut self, session_id: &str) {
        let now = Utc::now();
        let session = ActiveSession {
            id: session_id.to_string(),
            created_at: now,
            last_activity: now,
            message_count: 0,
            cost_tracker: SessionCostTracker::new(session_id),
        };
        self.sessions.insert(session_id.to_string(), session);
    }

    /// Record activity in a session
    pub fn record_activity(
        &mut self,
        session_id: &str,
        input_tokens: u64,
        output_tokens: u64,
        cost: f64,
    ) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.last_activity = Utc::now();
            session.message_count += 1;
            session
                .cost_tracker
                .record_api_call(input_tokens, output_tokens, cost);
        }
    }

    /// Close a session
    pub fn close_session(&mut self, session_id: &str) -> Option<ActiveSession> {
        self.sessions.remove(session_id)
    }

    /// Get active session count
    pub fn active_count(&self) -> usize {
        self.sessions.len()
    }

    /// Get runtime state
    pub fn get_state(&self) -> RuntimeState {
        let active_sessions: Vec<String> = self.sessions.keys().cloned().collect();

        // Estimate memory usage (simplified)
        let total_memory_mb = self.sessions.len() as f64 * 0.5; // Rough estimate

        let uptime = (Utc::now() - self.start_time).num_seconds() as u64;

        RuntimeState {
            active_sessions,
            total_memory_mb,
            uptime_seconds: uptime,
        }
    }

    /// Get session statistics
    pub fn get_stats(&self) -> SessionStats {
        let mut total_messages = 0usize;
        let mut total_cost = 0.0f64;

        for session in self.sessions.values() {
            total_messages += session.message_count;
            total_cost += session.cost_tracker.total_cost_usd;
        }

        SessionStats {
            active_sessions: self.sessions.len(),
            total_messages,
            total_cost_usd: total_cost,
            uptime_hours: (Utc::now() - self.start_time).num_seconds() as f64 / 3600.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionStats {
    pub active_sessions: usize,
    pub total_messages: usize,
    pub total_cost_usd: f64,
    pub uptime_hours: f64,
}

// ========================================================================
// Active PID Management (migrated from root src/session_active_pids.rs)
// ========================================================================

/// Get the active PIDs directory path (~/.carpai/active_pids)
fn active_pids_dir() -> Option<std::path::PathBuf> {
    dirs::home_dir().map(|d| d.join(".carpai").join("active_pids"))
}

/// Register a PID for a session (writes `dir/{session_id}` = `{pid}`)
pub fn register_active_pid(session_id: &str, pid: u32) {
    if let Some(dir) = active_pids_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(session_id), pid.to_string());
    }
}

/// Remove a PID registration for a session
pub fn unregister_active_pid(session_id: &str) {
    if let Some(dir) = active_pids_dir() {
        let _ = std::fs::remove_file(dir.join(session_id));
    }
}

/// Find the active session ID owned by the given process PID
pub fn find_active_session_id_by_pid(pid: u32) -> Option<String> {
    let dir = active_pids_dir()?;
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let session_id = entry.file_name().to_string_lossy().to_string();
        let stored = std::fs::read_to_string(entry.path()).ok()?;
        if stored.trim().parse::<u32>().ok()? == pid {
            return Some(session_id);
        }
    }
    None
}

/// List all active session IDs tracked in ~/.carpai/active_pids
pub fn active_session_ids() -> Vec<String> {
    let Some(dir) = active_pids_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .collect()
}

impl Default for SessionRuntimeManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_and_record() {
        let mut manager = SessionRuntimeManager::new();

        manager.create_session("test-session");
        manager.record_activity("test-session", 100, 200, 0.001);

        assert_eq!(manager.active_count(), 1);

        let stats = manager.get_stats();
        assert_eq!(stats.active_sessions, 1);
        assert_eq!(stats.total_messages, 1);
    }

    #[test]
    fn test_close_session() {
        let mut manager = SessionRuntimeManager::new();

        manager.create_session("temp-session");
        let closed = manager.close_session("temp-session");

        assert!(closed.is_some());
        assert_eq!(manager.active_count(), 0);
    }
}
