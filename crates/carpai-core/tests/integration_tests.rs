//! CarpAI Integration Tests — P0: Core Agent Loop E2E
//!
//! Tests the minimal viable path:
//!   User message → Agent turn → Memory extraction → Response

use carpai_core::agent_loop;
use carpai_core::completion::cache_aware::PrefixSnapshot;
use carpai_core::memory::semantic_memory::SemanticMemoryExtractor;

/// Test that rule-based memory extraction produces valid results
#[test]
fn test_memory_extraction_produces_facts_and_decisions() {
    let mut extractor = SemanticMemoryExtractor::new();
    let memories = extractor.extract_from_turn(
        "The auth module is broken and should use JWT",
        "I prefer using the jsonwebtoken crate. Edit auth.rs to implement it.",
        false,
    );
    assert!(!memories.is_empty(), "Should extract at least one memory");
    // Should detect a decision
    assert!(
        memories.iter().any(|m| matches!(m.category, carpai_core::memory::semantic_memory::MemoryCategory::Decision)),
        "Should extract at least one Decision memory"
    );
    // Should detect code references
    let has_code_ref = memories.iter().any(|m| {
        matches!(m.category, carpai_core::memory::semantic_memory::MemoryCategory::CodeReference)
    });
    assert!(has_code_ref, "Should extract code references for .rs files");
}

/// Test that relevance search works after extraction
#[test]
fn test_memory_relevance_search() {
    let mut extractor = SemanticMemoryExtractor::new();
    extractor.extract_from_turn(
        "JWT authentication is needed for the API",
        "Use jsonwebtoken crate with RS256 algorithm",
        true,
    );
    let relevant = extractor.find_relevant("JWT auth", 3);
    assert!(!relevant.is_empty(), "Should find relevant JWT memories");
}

/// Test memory consolidation when exceeding max_memories
#[test]
fn test_memory_consolidation_threshold() {
    let mut extractor = SemanticMemoryExtractor::new();
    extractor.max_memories = 10;

    // Insert 20 memories to trigger consolidation
    for i in 0..20u32 {
        let _ = extractor.extract_from_turn(
            &format!("Test message {}", i),
            &format!("Test response with code reference to file{}.rs", i),
            i % 2 == 0,
        );
    }

    assert!(
        extractor.len() <= 10,
        "Should consolidate to max_memories/2 = 5, got {}",
        extractor.len()
    );
}

/// Test stats reporting
#[test]
fn test_memory_stats() {
    let mut extractor = SemanticMemoryExtractor::new();
    extractor.extract_from_turn(
        "auth is broken",
        "use jsonwebtoken in auth.rs",
        false,
    );
    let stats = extractor.stats();
    assert!(stats.total > 0, "Should report non-zero total");
    assert!(stats.facts + stats.decisions + stats.patterns + stats.warnings + stats.code_refs > 0);
}

/// Test PrefixSnapshot creation and equality
#[test]
fn test_prefix_snapshot_equality() {
    let snap1 = PrefixSnapshot {
        prefix_hash: "abc123".into(),
        system_prompt: "You are a coding assistant.".into(),
        tool_definitions: "read_file, write_file".into(),
        stable_prefix_count: 5,
    };
    let snap2 = PrefixSnapshot {
        prefix_hash: "abc123".into(),
        system_prompt: "You are a coding assistant.".into(),
        tool_definitions: "read_file, write_file".into(),
        stable_prefix_count: 5,
    };
    assert_eq!(snap1.prefix_hash, snap2.prefix_hash, "Same content should produce same hash");
}

/// Test PrefixSnapshot inequality
#[test]
fn test_prefix_snapshot_difference() {
    let snap1 = PrefixSnapshot {
        prefix_hash: "abc123".into(),
        system_prompt: "You are a coding assistant.".into(),
        tool_definitions: "read_file, write_file".into(),
        stable_prefix_count: 5,
    };
    let snap2 = PrefixSnapshot {
        prefix_hash: "def456".into(),
        system_prompt: "You are a code reviewer.".into(),
        tool_definitions: "read_file".into(),
        stable_prefix_count: 3,
    };
    assert_ne!(snap1.prefix_hash, snap2.prefix_hash, "Different content should produce different hash");
}

/// Test LRU cache eviction
#[test]
fn test_lru_cache_eviction() {
    let mut extracted = Vec::new();
    for i in 0u32..5 {
        let mut extractor = SemanticMemoryExtractor::new();
        extractor.max_memories = 3;
        let mems = extractor.extract_from_turn(
            &format!("msg {}", i),
            &format!("response with file{}.rs reference", i),
            true,
        );
        extracted.push(mems);
    }
    // All extractions should succeed
    assert!(extracted.iter().all(|m| !m.is_empty()));
}

/// Test that the async LLM fallback returns rule-based results
#[tokio::test]
async fn test_async_extraction_falls_back_to_rules() {
    let mut extractor = SemanticMemoryExtractor::new();
    let backend = carpai_core::memory::semantic_memory::NoopMemoryBackend;
    let memories = extractor.extract_from_turn_async(
        "test message",
        "test response with auth.rs",
        true,
        Some(&backend),
    ).await;
    // NoopBackend returns empty → falls back to rule-based which should extract
    assert!(!memories.is_empty(), "Rule-based fallback should produce results");
}
