// Phase 1C: Types aligned with carpai-internal::memory_backend
//! Memory Agent - Integration layer for memory operations

use carpai_internal::memory_backend::{EnhancedMemoryEntry, TrustLevel, MemoryScope};
use std::collections::HashMap;

/// Memory query (Phase 1C: local type bridging to carpai-internal)
#[derive(Debug, Clone)]
pub struct EnhancedMemoryQuery {
    pub content_filter: Option<String>,
    pub scope: Option<MemoryScope>,
    pub min_trust_level: Option<TrustLevel>,
    pub limit: usize,
    pub offset: usize,
}

/// Memory agent for managing memory operations on behalf of agents
pub struct MemoryAgent {
    storage: HashMap<String, EnhancedMemoryEntry>,
}

impl MemoryAgent {
    pub fn new() -> Self {
        Self {
            storage: HashMap::new(),
        }
    }

    /// Store a memory entry
    pub async fn store(&mut self, entry: EnhancedMemoryEntry) {
        self.storage.insert(entry.base.id.clone(), entry);
    }

    /// Query memories with filters
    pub async fn query(&self, query: &EnhancedMemoryQuery) -> Vec<&EnhancedMemoryEntry> {
        let mut results = Vec::new();

        for entry in self.storage.values() {
            if let Some(ref scope) = query.scope {
                if entry.scope != *scope { continue; }
            }
            if let Some(min_trust) = query.min_trust_level {
                if trust_ord(entry.trust) < trust_ord(min_trust) { continue; }
            }
            if let Some(ref filter) = query.content_filter {
                if !entry.base.content.contains(filter) { continue; }
            }
            results.push(entry);
            if results.len() >= query.limit { break; }
        }

        results
    }

    /// Update memory trust level
    pub async fn update_trust(&mut self, memory_id: &str, new_level: TrustLevel) -> bool {
        if let Some(entry) = self.storage.get_mut(memory_id) {
            entry.trust = new_level;
            true
        } else {
            false
        }
    }

    /// Get memory statistics (uses strength as proxy for access count)
    pub fn get_stats(&self) -> MemoryAgentStats {
        let mut by_scope: HashMap<String, usize> = HashMap::new();
        let mut total_accesses = 0u64;

        for entry in self.storage.values() {
            *by_scope.entry(format!("{:?}", entry.scope)).or_insert(0) += 1;
            total_accesses += entry.strength as u64;
        }

        MemoryAgentStats {
            total_entries: self.storage.len(),
            by_scope,
            total_accesses,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryAgentStats {
    pub total_entries: usize,
    pub by_scope: HashMap<String, usize>,
    pub total_accesses: u64,
}

impl Default for MemoryAgent {
    fn default() -> Self { Self::new() }
}

/// Ordinal value for TrustLevel comparison (High > Medium > Low)
fn trust_ord(t: TrustLevel) -> u8 {
    match t {
        TrustLevel::High => 3,
        TrustLevel::Medium => 2,
        TrustLevel::Low => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carpai_internal::memory::{MemoryEntry, MemoryType};
    use chrono::Utc;

    fn make_entry(id: &str, content: &str, scope: MemoryScope) -> EnhancedMemoryEntry {
        EnhancedMemoryEntry {
            base: MemoryEntry {
                id: id.to_string(),
                content: content.to_string(),
                embedding: None,
                memory_type: MemoryType::Fact,
                metadata: std::collections::HashMap::new(),
                created_at: Utc::now(),
                expires_at: None,
                access_count: 0,
                scope: MemoryScope::Project,
                importance: 1.0,
            },
            confidence: 1.0,
            strength: 1,
            active: true,
            superseded_by: None,
            reinforcements: vec![],
            scope,
            trust: TrustLevel::Medium,
            source_session: None,
        }
    }

    #[tokio::test]
    async fn test_store_and_query() {
        let mut agent = MemoryAgent::new();
        agent.store(make_entry("mem1", "Test memory", MemoryScope::Project)).await;

        let query = EnhancedMemoryQuery {
            content_filter: Some("Test".to_string()),
            scope: None,
            min_trust_level: None,
            limit: 10,
            offset: 0,
        };

        let results = agent.query(&query).await;
        assert_eq!(results.len(), 1);
    }
}
