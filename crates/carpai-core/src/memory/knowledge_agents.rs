//! Knowledge Agents - Agents that operate on knowledge base
//! 已接线到 agent_loop.rs GLOBAL_KNOWLEDGE_AGENT

use crate::memory::knowledge::KnowledgeBase;

/// Knowledge agent for automated knowledge management
pub struct KnowledgeAgent {
    kb: KnowledgeBase,
}

impl KnowledgeAgent {
    pub fn new() -> Self {
        Self {
            kb: KnowledgeBase::new(),
        }
    }

    /// Process and store new knowledge
    pub async fn process_knowledge(&mut self, title: &str, content: &str, tags: Vec<String>) {
        use crate::memory::knowledge::KnowledgeEntry;
        
        let entry = KnowledgeEntry {
            id: format!("kb_{}", chrono::Utc::now().timestamp()),
            title: title.to_string(),
            content: content.to_string(),
            tags,
            confidence: 0.8,
            sources: vec!["agent".to_string()],
        };
        
        self.kb.add_entry(entry);
    }

    /// Query knowledge base
    pub fn query(&self, tags: &[String]) -> Vec<String> {
        let entries = self.kb.search_by_tags(tags);
        entries.iter().map(|e| e.title.clone()).collect()
    }

    /// Get knowledge base size
    pub fn kb_size(&self) -> usize {
        self.kb.len()
    }
}

impl Default for KnowledgeAgent {
    fn default() -> Self {
        Self::new()
    }
}
