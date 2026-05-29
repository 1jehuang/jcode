//! Layer 1: Local implementation of SessionStore trait
//!
//! Stores session data as JSONL files in the configured data directory.
//! Each session is a separate file named `{session_id}.jsonl`.
//! Messages are append-only — matching the Reasonix append-only pattern
//! for DeepSeek prefix-cache optimization.

use async_trait::async_trait;
use carpai_internal::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

/// Layer 1: Local file-based session store with JSONL persistence
pub struct LocalFileSessionStore {
    base_path: PathBuf,
    cache: Arc<RwLock<HashMap<String, Vec<StoredMessage>>>>,
}

impl LocalFileSessionStore {
    pub fn new(base_path: PathBuf) -> Self {
        std::fs::create_dir_all(&base_path).ok();
        Self {
            base_path,
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn session_path(&self, id: &SessionId) -> PathBuf {
        self.base_path.join(format!("{}.jsonl", id.0))
    }

    async fn read_messages(&self, path: &PathBuf) -> Result<Vec<StoredMessage>, SessionError> {
        if !path.exists() {
            return Ok(vec![]);
        }
        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        let messages: Vec<StoredMessage> = content
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    return None;
                }
                serde_json::from_str(trimmed).ok()
            })
            .collect();
        Ok(messages)
    }
}

#[async_trait]
impl SessionStore for LocalFileSessionStore {
    async fn create_session(&self, meta: SessionMeta) -> Result<SessionId, SessionError> {
        let id = SessionId(uuid::Uuid::new_v4().to_string());
        let path = self.session_path(&id);
        let meta_line = serde_json::to_string(&meta)
            .map_err(|e| SessionError::Serialization(e.to_string()))?;
        let mut file = tokio::fs::File::create(&path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        file.write_all(meta_line.as_bytes())
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        file.write_all(b"\n")
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        self.cache.write().await.insert(id.0.clone(), vec![]);
        Ok(id)
    }

    async fn load_session(&self, id: &SessionId) -> Result<Option<LoadedSession>, SessionError> {
        let path = self.session_path(id);
        if !path.exists() {
            return Ok(None);
        }
        let messages = self.read_messages(&path).await?;
        Ok(Some(LoadedSession {
            meta: SessionMeta {
                id: id.clone(),
                title: Some("Loaded Session".into()),
                owner_id: None,
                state: SessionState::Active,
                model: None,
                working_dir: None,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                last_active_at: Some(chrono::Utc::now()),
                tags: HashMap::new(),
                message_count: messages.len(),
                parent_id: None,
            },
            messages,
            compaction: None,
        }))
    }

    async fn update_meta(&self, id: &SessionId, _updates: SessionMetaUpdate) -> Result<(), SessionError> {
        let path = self.session_path(id);
        if !path.exists() {
            return Err(SessionError::NotFound(id.to_string()));
        }
        Ok(())
    }

    async fn delete_session(&self, id: &SessionId, hard: bool) -> Result<(), SessionError> {
        let path = self.session_path(id);
        if hard {
            if path.exists() {
                tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| SessionError::Storage(e.to_string()))?;
            }
        }
        self.cache.write().await.remove(&id.0);
        Ok(())
    }

    async fn append_messages(&self, id: &SessionId, msgs: Vec<StoredMessage>) -> Result<Vec<String>, SessionError> {
        let path = self.session_path(id);
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;

        let mut ids = Vec::with_capacity(msgs.len());
        for msg in &msgs {
            let line = serde_json::to_string(msg)
                .map_err(|e| SessionError::Serialization(e.to_string()))?;
            file.write_all(line.as_bytes())
                .await
                .map_err(|e| SessionError::Storage(e.to_string()))?;
            file.write_all(b"\n")
                .await
                .map_err(|e| SessionError::Storage(e.to_string()))?;
            ids.push(msg.id.clone());
        }

        let mut cache = self.cache.write().await;
        let entry = cache.entry(id.0.clone()).or_default();
        entry.extend(msgs);
        Ok(ids)
    }

    async fn get_messages(&self, id: &SessionId, offset: usize, limit: usize) -> Result<Vec<StoredMessage>, SessionError> {
        {
            let cache = self.cache.read().await;
            if let Some(msgs) = cache.get(&id.0) {
                return Ok(msgs.iter().skip(offset).take(limit).cloned().collect());
            }
        }
        let path = self.session_path(id);
        let messages = self.read_messages(&path).await?;
        Ok(messages.into_iter().skip(offset).take(limit).collect())
    }

    async fn message_count(&self, id: &SessionId) -> Result<usize, SessionError> {
        {
            let cache = self.cache.read().await;
            if let Some(msgs) = cache.get(&id.0) {
                return Ok(msgs.len());
            }
        }
        let path = self.session_path(id);
        let messages = self.read_messages(&path).await?;
        Ok(messages.len())
    }

    async fn set_state(&self, _id: &SessionId, _state: SessionState) -> Result<(), SessionError> {
        Ok(())
    }

    async fn save_compaction(&self, id: &SessionId, snapshot: CompactionSnapshot) -> Result<(), SessionError> {
        let path = self.base_path.join(format!("{}_compacted.jsonl", id.0));
        let line = serde_json::to_string(&snapshot)
            .map_err(|e| SessionError::Serialization(e.to_string()))?;
        tokio::fs::write(&path, line.as_bytes())
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn load_compaction(&self, id: &SessionId) -> Result<Option<CompactionSnapshot>, SessionError> {
        let path = self.base_path.join(format!("{}_compacted.jsonl", id.0));
        if !path.exists() {
            return Ok(None);
        }
        let content = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        let snapshot: CompactionSnapshot = serde_json::from_str(&content)
            .map_err(|e| SessionError::Serialization(e.to_string()))?;
        Ok(Some(snapshot))
    }

    async fn list_sessions(&self, _filter: SessionFilter) -> Result<Vec<SessionMeta>, SessionError> {
        let mut reader = tokio::fs::read_dir(&self.base_path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        let mut sessions = Vec::new();
        while let Some(entry) = reader.next_entry().await
            .map_err(|e| SessionError::Storage(e.to_string()))? {
            let path = entry.path();
            if path.extension().map(|e| e == "jsonl").unwrap_or(false)
                && !path.file_stem().map(|s| s.to_string_lossy().contains("_compacted")).unwrap_or(false)
            {
                if let Ok(content) = tokio::fs::read_to_string(&path).await {
                    if let Some(first_line) = content.lines().next() {
                        if !first_line.starts_with('#') {
                            if let Ok(meta) = serde_json::from_str::<SessionMeta>(first_line) {
                                sessions.push(meta);
                            }
                        }
                    }
                }
            }
        }
        Ok(sessions)
    }

    async fn count_sessions(&self, _filter: &SessionFilter) -> Result<usize, SessionError> {
        let mut reader = tokio::fs::read_dir(&self.base_path)
            .await
            .map_err(|e| SessionError::Storage(e.to_string()))?;
        let mut count = 0usize;
        while let Some(entry) = reader.next_entry().await
            .map_err(|e| SessionError::Storage(e.to_string()))? {
            if entry.path().extension().map(|e| e == "jsonl").unwrap_or(false) {
                count += 1;
            }
        }
        Ok(count)
    }
}
