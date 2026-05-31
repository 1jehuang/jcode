// Phase 1C: Types aligned with carpai-internal::memory_backend
//! Memory Compaction - Efficient memory storage optimization

use carpai_internal::memory_backend::EnhancedMemoryEntry;
use chrono::{Duration, Utc};
use std::collections::HashMap;

/// Options for memory cleanup
#[derive(Debug, Clone)]
pub struct CleanupOptions {
    pub older_than_days: Option<i64>,
    pub min_access_count: Option<u64>,
    pub min_trust_level: Option<u32>,
    pub scopes_to_clean: Vec<carpai_internal::memory_backend::MemoryScope>,
}

/// Result of a cleanup operation
#[derive(Debug, Clone)]
pub struct CleanupResult {
    pub entries_removed: usize,
    pub entries_archived: usize,
    pub space_freed_bytes: u64,
}

/// Memory compactor for optimizing storage
pub struct MemoryCompactor;

impl MemoryCompactor {
    pub fn new() -> Self {
        Self
    }

    /// Compact memories based on cleanup options.
    /// Uses Phase 1C aligned types from carpai_internal::memory_backend.
    pub fn compact(
        &self,
        memories: &mut Vec<EnhancedMemoryEntry>,
        options: &CleanupOptions,
    ) -> CleanupResult {
        let now = Utc::now();
        let mut removed = 0usize;
        let mut space_freed = 0u64;

        memories.retain(|memory| {
            let mut should_remove = false;

            // Age-based cleanup (uses created_at since updated_at not on standard MemoryEntry)
            if let Some(older_than) = options.older_than_days {
                let age = now.signed_duration_since(memory.base.created_at);
                if age > Duration::days(older_than) {
                    should_remove = true;
                }
            }

            // Access count (use strength as proxy for access frequency)
            if let Some(min_access) = options.min_access_count {
                let access_proxy = memory.strength as u64;
                if access_proxy < min_access {
                    should_remove = true;
                }
            }

            // Trust level (use confidence as proxy)
            if let Some(min_trust) = options.min_trust_level {
                let trust_score = (memory.confidence * 100.0) as u32;
                if trust_score < min_trust {
                    should_remove = true;
                }
            }

            // Scope filter
            let in_scope = options.scopes_to_clean.is_empty()
                || options.scopes_to_clean.contains(&memory.scope);

            if should_remove && in_scope {
                space_freed += memory.base.content.len() as u64;
                removed += 1;
                false
            } else {
                true
            }
        });

        CleanupResult {
            entries_removed: removed,
            entries_archived: 0,
            space_freed_bytes: space_freed,
        }
    }

    /// Merge similar memories to reduce redundancy
    pub fn merge_similar(&self, memories: &mut Vec<EnhancedMemoryEntry>) -> usize {
        let mut seen_contents = HashMap::new();
        let mut merged = 0usize;

        memories.retain(|memory| {
            let key: String = memory.base.content.chars().take(50).collect();
            if seen_contents.contains_key(&key) {
                merged += 1;
                false
            } else {
                seen_contents.insert(key, memory.base.id.clone());
                true
            }
        });

        merged
    }
}

impl Default for MemoryCompactor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carpai_internal::memory::{MemoryEntry, MemoryType};
    use carpai_internal::memory_backend::{MemoryScope, TrustLevel};

    fn make_memory(id: &str, content: &str, days_old: i64, strength: u32, scope: MemoryScope) -> EnhancedMemoryEntry {
        EnhancedMemoryEntry {
            base: MemoryEntry {
                id: id.to_string(),
                content: content.to_string(),
                embedding: None,
                memory_type: MemoryType::Fact,
                metadata: std::collections::HashMap::new(),
                created_at: Utc::now() - Duration::days(days_old),
                expires_at: None,
                access_count: 0,
                scope: MemoryScope::Project,
                importance: 1.0,
            },
            confidence: 1.0,
            strength,
            active: true,
            superseded_by: None,
            reinforcements: vec![],
            scope,
            trust: TrustLevel::Medium,
            source_session: None,
        }
    }

    #[test]
    fn test_compact_old_memories() {
        let compactor = MemoryCompactor::new();
        let mut memories = vec![
            make_memory("old", "Old memory", 100, 0, MemoryScope::Project),
            make_memory("new", "New memory", 0, 10, MemoryScope::Project),
        ];

        let options = CleanupOptions {
            older_than_days: Some(30),
            min_access_count: None,
            min_trust_level: None,
            scopes_to_clean: vec![MemoryScope::Project],
        };

        let result = compactor.compact(&mut memories, &options);
        assert_eq!(result.entries_removed, 1);
        assert_eq!(memories.len(), 1);
    }
}
