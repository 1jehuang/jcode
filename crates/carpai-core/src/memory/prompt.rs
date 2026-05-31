// Phase 1C: Types aligned with carpai-internal::memory_backend
//! Memory Prompt - Memory-aware prompt construction

use carpai_internal::memory_backend::{EnhancedMemoryEntry, MemoryScope};

/// Inject memory context into prompts
pub struct MemoryPromptBuilder {
    max_memories: usize,
    include_scope: Vec<MemoryScope>,
}

impl MemoryPromptBuilder {
    pub fn new() -> Self {
        Self {
            max_memories: 5,
            include_scope: vec![MemoryScope::Global, MemoryScope::Project, MemoryScope::All],
        }
    }

    pub fn with_max_memories(mut self, max: usize) -> Self {
        self.max_memories = max;
        self
    }

    pub fn with_scopes(mut self, scopes: Vec<MemoryScope>) -> Self {
        self.include_scope = scopes;
        self
    }

    /// Build prompt with memory context (uses standard EnhancedMemoryEntry)
    pub fn build_with_memories(
        &self,
        base_prompt: &str,
        memories: &[EnhancedMemoryEntry],
    ) -> String {
        let mut prompt = base_prompt.to_string();

        if !memories.is_empty() {
            prompt.push_str("\n\n## Relevant Context from Memory\n\n");

            let relevant: Vec<&EnhancedMemoryEntry> = memories
                .iter()
                .filter(|m| self.include_scope.contains(&m.scope))
                .take(self.max_memories)
                .collect();

            for (i, memory) in relevant.iter().enumerate() {
                prompt.push_str(&format!(
                    "{}. [{:?}] {}\n",
                    i + 1,
                    memory.trust,
                    memory.base.content
                ));
            }
        }

        prompt
    }
}

impl Default for MemoryPromptBuilder {
    fn default() -> Self { Self::new() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use carpai_internal::memory::{MemoryEntry, MemoryType};
    use chrono::Utc;

    fn make_entry(content: &str, scope: MemoryScope) -> EnhancedMemoryEntry {
        EnhancedMemoryEntry {
            base: MemoryEntry {
                id: "test".into(),
                content: content.into(),
                embedding: None,
                memory_type: MemoryType::Fact,
                metadata: std::collections::HashMap::new(),
                created_at: Utc::now(),
                expires_at: None,
                access_count: 0,
                scope,
                importance: 1.0,
            },
            confidence: 1.0,
            strength: 1,
            active: true,
            superseded_by: None,
            reinforcements: vec![],
            scope,
            trust: carpai_internal::memory_backend::TrustLevel::High,
            source_session: None,
        }
    }

    #[test]
    fn test_build_prompt_with_memories() {
        let builder = MemoryPromptBuilder::new();
        let memories = vec![make_entry("Important fact 1", MemoryScope::Global)];
        let prompt = builder.build_with_memories("Base question", &memories);
        assert!(prompt.contains("Base question"));
        assert!(prompt.contains("Important fact 1"));
    }
}
