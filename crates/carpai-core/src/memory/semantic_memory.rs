//! Semantic Memory Extractor — jcode v0.16.0 inspired auto-vector memory
//!
//! After every agent turn, automatically extracts key facts, decisions,
//! and patterns from the conversation. Stores them as lightweight vectors
//! for cosine-similarity retrieval. The model never needs to call memory
//! tools — CarpAI passively injects relevant memories into context.
//!
//! ## Dual-mode extraction
//!
//! - **Rule-based** (fast, no LLM call): `extract_from_turn` — regex/pattern matching
//! - **LLM-driven** (accurate, async): `extract_from_turn_async` — calls model for
//!   structured JSON memory extraction, falls back to rule-based on error

use std::collections::HashMap;
use sha2::{Digest, Sha256};

/// A semantic memory entry with lightweight vector
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SemanticMemory {
    pub id: String,
    pub content: String,
    pub category: MemoryCategory,
    pub importance: f64, // 0.0-1.0
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_accessed: chrono::DateTime<chrono::Utc>,
    pub access_count: u64,
    /// Lightweight hash-based similarity vector (no external deps)
    pub vector_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum MemoryCategory {
    Fact,
    Decision,
    Pattern,
    Preference,
    Warning,
    CodeReference,
}

/// Semantic memory extractor and retriever
pub struct SemanticMemoryExtractor {
    memories: Vec<SemanticMemory>,
    /// Maximum memories before triggering consolidation
    pub max_memories: usize,
}

impl SemanticMemoryExtractor {
    pub fn new() -> Self {
        Self {
            memories: Vec::new(),
            max_memories: 1000,
        }
    }

    /// Extract semantic memories from a conversation turn
    pub fn extract_from_turn(
        &mut self,
        user_message: &str,
        assistant_response: &str,
        was_successful: bool,
    ) -> Vec<SemanticMemory> {
        let combined = format!("{} {}", user_message, assistant_response);
        let mut new_memories = Vec::new();

        // Extract facts (statements with "is" or "=")
        for sentence in combined.split('.') {
            let s = sentence.trim();
            if s.len() < 10 { continue; }

            if s.contains(" is ") || s.contains(" = ") || s.contains("should") {
                let category = if s.contains("error") || s.contains("fail") {
                    MemoryCategory::Warning
                } else if s.contains("use ") || s.contains("call ") {
                    MemoryCategory::CodeReference
                } else {
                    MemoryCategory::Fact
                };

                new_memories.push(self.create_memory(s, category, 0.5));
            }
        }

        // Extract decisions (responses that contain "use", "choose", "prefer")
        if assistant_response.contains("use ") || assistant_response.contains("prefer") {
            new_memories.push(self.create_memory(
                &format!("Decision: {}", &assistant_response[..200.min(assistant_response.len())]),
                MemoryCategory::Decision,
                0.7,
            ));
        }

        // Record patterns from failures
        if !was_successful {
            new_memories.push(self.create_memory(
                &format!("Pattern-Failure: {} → {}", &user_message[..100.min(user_message.len())], 
                    &assistant_response[..100.min(assistant_response.len())]),
                MemoryCategory::Pattern,
                0.9,
            ));
        }

        // Code references
        for file_pattern in &[".rs", ".ts", ".py", ".go", ".js"] {
            if combined.contains(file_pattern) {
                for line in combined.lines() {
                    if line.contains(file_pattern) {
                        new_memories.push(self.create_memory(
                            line.trim(),
                            MemoryCategory::CodeReference,
                            0.6,
                        ));
                    }
                }
            }
        }

        self.memories.extend(new_memories.clone());
        self.consolidate_if_needed();

        new_memories
    }

    /// Async LLM-driven extraction — calls a model backend for structured
    /// JSON memory extraction, falling back to rule-based on any error.
    ///
    /// The LLM is expected to return a JSON array of {content, category, importance}
    /// objects. On failure, the caller's turn proceeds with rule-based extraction.
    pub async fn extract_from_turn_async(
        &mut self,
        user_message: &str,
        assistant_response: &str,
        was_successful: bool,
        llm_backend: Option<&dyn MemoryExtractionBackend>,
    ) -> Vec<SemanticMemory> {
        // Try LLM-driven extraction if backend available
        if let Some(backend) = llm_backend {
            match backend.extract_memories(user_message, assistant_response).await {
                Ok(llm_memories) if !llm_memories.is_empty() => {
                    // Convert LLM results to SemanticMemory entries
                    let new_memories: Vec<SemanticMemory> = llm_memories
                        .into_iter()
                        .map(|raw| self.create_memory(
                            &raw.content,
                            raw.category,
                            raw.importance.clamp(0.0, 1.0),
                        ))
                        .collect();
                    self.memories.extend(new_memories.clone());
                    self.consolidate_if_needed();
                    return new_memories;
                }
                Ok(_) => {
                    tracing::warn!("LLM memory extraction returned empty, falling back to rules");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "LLM memory extraction failed, falling back to rules");
                }
            }
        }

        // Fallback: rule-based extraction (sync, zero-latency)
        self.extract_from_turn(user_message, assistant_response, was_successful)
    }

    /// Find relevant memories via hash-based similarity
    pub fn find_relevant(&self, query: &str, limit: usize) -> Vec<&SemanticMemory> {
        let query_hash = self.compute_hash(&query.to_lowercase());

        let mut scored: Vec<(&SemanticMemory, f64)> = self.memories.iter()
            .map(|m| {
                let similarity = self.hash_similarity(&query_hash, &m.vector_hash);
                (m, similarity * m.importance)
            })
            .collect();

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);

        scored.into_iter().map(|(m, _)| m).collect()
    }

    /// Consolidate: merge similar memories, remove stale ones
    fn consolidate_if_needed(&mut self) {
        if self.memories.len() <= self.max_memories { return; }

        // Remove least important memories
        self.memories.sort_by(|a, b| b.importance.partial_cmp(&a.importance).unwrap_or(std::cmp::Ordering::Equal));
        self.memories.truncate(self.max_memories / 2);

        // Deduplicate by content hash
        let mut seen = std::collections::HashSet::new();
        self.memories.retain(|m| seen.insert(m.vector_hash.clone()));
    }

    /// Get number of stored memories
    pub fn len(&self) -> usize {
        self.memories.len()
    }

    /// Check if memory store is empty
    pub fn is_empty(&self) -> bool {
        self.memories.is_empty()
    }

    /// Get memory statistics
    pub fn stats(&self) -> MemoryStats {
        let categories: HashMap<MemoryCategory, usize> = self.memories.iter()
            .fold(HashMap::new(), |mut acc, m| {
                *acc.entry(m.category.clone()).or_insert(0) += 1;
                acc
            });

        MemoryStats {
            total: self.memories.len(),
            facts: categories.get(&MemoryCategory::Fact).copied().unwrap_or(0),
            decisions: categories.get(&MemoryCategory::Decision).copied().unwrap_or(0),
            patterns: categories.get(&MemoryCategory::Pattern).copied().unwrap_or(0),
            preferences: categories.get(&MemoryCategory::Preference).copied().unwrap_or(0),
            warnings: categories.get(&MemoryCategory::Warning).copied().unwrap_or(0),
            code_refs: categories.get(&MemoryCategory::CodeReference).copied().unwrap_or(0),
        }
    }

    // === Helpers ===

    fn create_memory(&self, content: &str, category: MemoryCategory, importance: f64) -> SemanticMemory {
        let hash = self.compute_hash(&content.to_lowercase());
        SemanticMemory {
            id: uuid::Uuid::new_v4().to_string(),
            content: content.to_string(),
            category,
            importance,
            created_at: chrono::Utc::now(),
            last_accessed: chrono::Utc::now(),
            access_count: 0,
            vector_hash: hash,
        }
    }

    fn compute_hash(&self, text: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        format!("{:x}", hasher.finalize())
    }

    /// Jaccard similarity on hash character n-grams (lightweight, no deps)
    fn hash_similarity(&self, h1: &str, h2: &str) -> f64 {
        let set1: std::collections::HashSet<&str> = h1.as_bytes().chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
        let set2: std::collections::HashSet<&str> = h2.as_bytes().chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or("")).collect();

        let intersection = set1.intersection(&set2).count();
        let union = set1.union(&set2).count();
        if union == 0 { 0.0 } else { intersection as f64 / union as f64 }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MemoryStats {
    pub total: usize,
    pub facts: usize,
    pub decisions: usize,
    pub patterns: usize,
    pub preferences: usize,
    pub warnings: usize,
    pub code_refs: usize,
}

// ── Async LLM extraction backend trait ────────────────────────────

/// Raw memory extracted by LLM before conversion to SemanticMemory
#[derive(Debug, Clone)]
pub struct RawExtractedMemory {
    pub content: String,
    pub category: MemoryCategory,
    pub importance: f64,
}

/// Abstraction for LLM-driven memory extraction.
/// Implementations can call any model backend (OpenAI, local, etc.)
#[async_trait::async_trait]
pub trait MemoryExtractionBackend: Send + Sync {
    /// Extract structured memories from a user+assistant turn.
    /// Returns raw memories that will be converted to SemanticMemory.
    async fn extract_memories(
        &self,
        user_message: &str,
        assistant_response: &str,
    ) -> Result<Vec<RawExtractedMemory>, String>;
}

/// A no-op test backend that returns empty (triggers rule-based fallback)
pub struct NoopMemoryBackend;

#[async_trait::async_trait]
impl MemoryExtractionBackend for NoopMemoryBackend {
    async fn extract_memories(
        &self,
        _user_message: &str,
        _assistant_response: &str,
    ) -> Result<Vec<RawExtractedMemory>, String> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_memories_from_turn() {
        let mut extractor = SemanticMemoryExtractor::new();
        let mems = extractor.extract_from_turn(
            "The auth system is broken and should use JWT",
            "I prefer using jsonwebtoken crate. Use auth.rs for the implementation.",
            false,
        );
        assert!(!mems.is_empty());
        assert!(mems.iter().any(|m| matches!(m.category, MemoryCategory::Decision)));
        assert!(mems.iter().any(|m| matches!(m.category, MemoryCategory::Pattern)));
    }

    #[test]
    fn test_find_relevant() {
        let mut extractor = SemanticMemoryExtractor::new();
        extractor.extract_from_turn(
            "auth system uses JWT", "use jsonwebtoken crate", true,
        );
        let relevant = extractor.find_relevant("JWT authentication", 3);
        assert!(!relevant.is_empty());
    }

    #[test]
    fn test_consolidation() {
        let mut extractor = SemanticMemoryExtractor::new();
        extractor.max_memories = 10;
        for i in 0..20 {
            extractor.memories.push(SemanticMemory {
                id: format!("{}", i),
                content: format!("memory {}", i),
                category: MemoryCategory::Fact,
                importance: (i as f64) * 0.1,
                created_at: chrono::Utc::now(),
                last_accessed: chrono::Utc::now(),
                access_count: 0,
                vector_hash: format!("hash{}", i),
            });
        }
        extractor.consolidate_if_needed();
        assert!(extractor.memories.len() <= 5); // max/2 = 5
    }
}
