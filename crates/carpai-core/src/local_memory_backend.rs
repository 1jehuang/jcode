//! Layer 1: Local implementation of MemoryBackend trait
//!
//! JSONL-based persistent memory store with in-memory caching.
//! Supports all MemoryBackend operations including vector search stubs,
//! dedup, consolidation, and cleanup.

use async_trait::async_trait;
use carpai_internal::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Layer 1: Local memory backend with JSONL persistence
pub struct LocalMemoryBackend {
    base_path: PathBuf,
    /// In-memory store for fast access
    store: Arc<RwLock<HashMap<String, EnhancedMemoryEntry>>>,
}

impl LocalMemoryBackend {
    pub fn new(base_path: PathBuf) -> Self {
        std::fs::create_dir_all(&base_path).ok();
        let mut backend = Self {
            base_path,
            store: Arc::new(RwLock::new(HashMap::new())),
        };
        // Load existing entries from disk on startup
        backend.load_from_disk();
        backend
    }

    /// Load persisted entries from JSONL file on disk
    fn load_from_disk(&mut self) {
        let path = self.base_path.join("memories.jsonl");
        if !path.exists() {
            return;
        }
        if let Ok(content) = std::fs::read_to_string(&path) {
            for line in content.lines() {
                if let Ok(entry) = serde_json::from_str::<EnhancedMemoryEntry>(line) {
                    let mut store = self.store.blocking_write();
                    store.insert(entry.base.id.clone(), entry);
                }
            }
        }
    }

    /// Persist all entries to JSONL file
    async fn persist(&self) -> Result<(), MemoryError> {
        let path = self.base_path.join("memories.jsonl");
        let store = self.store.read().await;
        let mut content = String::new();
        for entry in store.values() {
            if let Ok(line) = serde_json::to_string(entry) {
                content.push_str(&line);
                content.push('\n');
            }
        }
        tokio::fs::write(&path, content)
            .await
            .map_err(|e| MemoryError::StorageError(e.to_string()))?;
        Ok(())
    }
}

#[async_trait]
impl MemoryBackend for LocalMemoryBackend {
    async fn store(&self, entry: EnhancedMemoryEntry) -> Result<String, MemoryError> {
        let id = entry.base.id.clone();
        {
            let mut store = self.store.write().await;
            store.insert(id.clone(), entry);
        }
        self.persist().await?;
        Ok(id)
    }

    async fn retrieve(&self, id: &str) -> Result<Option<EnhancedMemoryEntry>, MemoryError> {
        let store = self.store.read().await;
        Ok(store.get(id).cloned())
    }

    async fn search(
        &self,
        query: &EnhancedMemoryQuery,
    ) -> Result<Vec<EnhancedMemoryEntry>, MemoryError> {
        let store = self.store.read().await;
        let mut results: Vec<EnhancedMemoryEntry> = store
            .values()
            .filter(|entry| {
                // Apply text filter
                if let Some(ref text) = query.text_query {
                    if !entry.base.content.to_lowercase().contains(&text.to_lowercase()) {
                        return false;
                    }
                }
                // Apply scope filter
                if let Some(scope) = query.scope {
                    if entry.scope != scope {
                        return false;
                    }
                }
                // Apply type filter
                if let Some(mtype) = query.memory_type {
                    if entry.base.memory_type != mtype {
                        return false;
                    }
                }
                // Apply active filter
                if query.active_only && !entry.active {
                    return false;
                }
                true
            })
            .cloned()
            .collect();

        // Sort by relevance (simple: access_count desc)
        results.sort_by(|a, b| b.base.access_count.cmp(&a.base.access_count));

        if let Some(limit) = query.limit {
            results.truncate(limit);
        }
        Ok(results)
    }

    async fn delete(&self, id: &str) -> Result<(), MemoryError> {
        {
            let mut store = self.store.write().await;
            store.remove(id);
        }
        self.persist().await?;
        Ok(())
    }

    async fn update(
        &self,
        id: &str,
        updates: &EnhancedMemoryUpdate,
    ) -> Result<EnhancedMemoryEntry, MemoryError> {
        let mut store = self.store.write().await;
        let entry = store
            .get_mut(id)
            .ok_or_else(|| MemoryError::NotFound(id.to_string()))?;

        if let Some(content) = &updates.content {
            entry.base.content = content.clone();
        }
        if let Some(meta) = &updates.metadata {
            entry.base.metadata.extend(meta.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        if let Some(scope) = updates.scope {
            entry.scope = scope;
        }
        if let Some(trust) = updates.trust {
            entry.trust = trust;
        }
        if let Some(active) = updates.active {
            entry.active = active;
        }

        let result = entry.clone();
        drop(store);
        self.persist().await?;
        Ok(result)
    }

    async fn vector_search(
        &self,
        _embedding: &[f32],
        _limit: usize,
        _options: &VectorSearchOptions,
    ) -> Result<Vec<VectorSearchResult>, MemoryError> {
        // Local backend doesn't support vector search
        Ok(vec![])
    }

    async fn upsert_embedding(
        &self,
        _memory_id: &str,
        _embedding: Vec<f32>,
    ) -> Result<(), MemoryError> {
        // Local backend doesn't support vector embeddings
        Ok(())
    }

    async fn find_duplicate(
        &self,
        content: &str,
        _threshold: f32,
    ) -> Result<Option<String>, MemoryError> {
        let store = self.store.read().await;
        for entry in store.values() {
            if entry.base.content == content {
                return Ok(Some(entry.base.id.clone()));
            }
        }
        Ok(None)
    }

    async fn reinforce(
        &self,
        id: &str,
        session_id: &str,
        message_index: usize,
    ) -> Result<(), MemoryError> {
        let mut store = self.store.write().await;
        if let Some(entry) = store.get_mut(id) {
            entry.strength += 1;
            entry.base.access_count += 1;
            entry.base.last_accessed = chrono::Utc::now();
            entry.reinforcements.push(Reinforcement {
                session_id: session_id.to_string(),
                message_index,
                timestamp: chrono::Utc::now(),
            });
        }
        Ok(())
    }

    async fn consolidate(
        &self,
        primary_id: &str,
        merge_ids: &[String],
    ) -> Result<EnhancedMemoryEntry, MemoryError> {
        let mut store = self.store.write().await;

        // Phase 1: Collect merge data from secondary entries (temporary mutable borrow)
        let mut add_reinforcements = Vec::new();
        let mut add_strength = 0u32;
        for merge_id in merge_ids {
            if let Some(merged) = store.remove(merge_id.as_str()) {
                add_reinforcements.extend(merged.reinforcements);
                add_strength += merged.strength;
            }
        }

        // Phase 2: Mutate primary (separate borrow, no conflict)
        let primary = store
            .get_mut(primary_id)
            .ok_or_else(|| MemoryError::NotFound(primary_id.to_string()))?;
        primary.reinforcements.extend(add_reinforcements);
        primary.strength += add_strength;
        primary.base.access_count += 1;
        Ok(primary.clone())
    }

    async fn get_by_scope(
        &self,
        scope: MemoryScope,
        _project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EnhancedMemoryEntry>, MemoryError> {
        let store = self.store.read().await;
        let mut results: Vec<EnhancedMemoryEntry> = store
            .values()
            .filter(|e| {
                matches!(
                    (scope, e.scope),
                    (MemoryScope::All, _)
                        | (MemoryScope::Global, MemoryScope::Global)
                        | (MemoryScope::Project, MemoryScope::Project)
                )
            })
            .take(limit)
            .cloned()
            .collect();
        results.sort_by(|a, b| b.base.access_count.cmp(&a.base.access_count));
        Ok(results)
    }

    async fn stats(&self, _scope: Option<MemoryScope>) -> Result<EnhancedMemoryStats, MemoryError> {
        let store = self.store.read().await;
        let mut count_by_type = HashMap::new();
        let mut count_by_trust = HashMap::new();
        let mut count_by_scope = HashMap::new();
        let mut total_confidence = 0.0f32;
        let mut storage_size = 0u64;

        for entry in store.values() {
            *count_by_type.entry(entry.base.memory_type).or_insert(0) += 1;
            *count_by_trust.entry(entry.trust).or_insert(0) += 1;
            *count_by_scope.entry(entry.scope).or_insert(0) += 1;
            total_confidence += entry.confidence;
            storage_size += entry.base.content.len() as u64;
        }

        let count = store.len();
        Ok(EnhancedMemoryStats {
            total_count: count,
            count_by_scope,
            count_by_type,
            count_by_trust,
            avg_confidence: if count > 0 { total_confidence / count as f32 } else { 0.0 },
            storage_size_bytes: storage_size,
            stale_count: 0,
            superseded_count: 0,
        })
    }

    async fn cleanup(&self, options: &CleanupOptions) -> Result<CleanupResult, MemoryError> {
        let mut pruned_count = 0;
        let mut freed_bytes = 0u64;
        let errors = Vec::new();

        {
            let mut store = self.store.write().await;
            store.retain(|_id, entry| {
                // Check age
                if let Some(ref older_than) = options.older_than {
                    if entry.base.created_at < *older_than {
                        pruned_count += 1;
                        freed_bytes += entry.base.content.len() as u64;
                        return false;
                    }
                }
                // Check confidence
                if let Some(min_confidence) = options.below_confidence {
                    if entry.confidence < min_confidence {
                        pruned_count += 1;
                        freed_bytes += entry.base.content.len() as u64;
                        return false;
                    }
                }
                true
            });
        }

        // Hard delete if needed
        if options.hard_delete {
            let path = self.base_path.join("memories.jsonl");
            if path.exists() {
                tokio::fs::remove_file(&path)
                    .await
                    .map_err(|e| MemoryError::StorageError(e.to_string()))?;
            }
        } else {
            self.persist().await?;
        }

        Ok(CleanupResult {
            pruned_count,
            superseded_count: 0,
            freed_bytes,
            errors,
        })
    }
}
