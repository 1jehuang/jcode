# AutoGPT — Autonomous Agent Patterns for CarpAI
Source: Significant-Gravitas/AutoGPT (165K stars)
License: MIT
Adapted: 2026-06-09

## Key Patterns Absorbed

### 1. Task Decomposition Pipeline
```
User Goal → AutoGPT breaks into Sub-tasks → Executes → Validates → Iterates
```
CarpAI equivalent: ExperimentLoop + delivery_pipeline.rs

### 2. Plugin Market Model (For CarpAI Skill Market v2.0)
AutoGPT's success comes from its plugin ecosystem. CarpAI can replicate:
- Community-contributed SKILL.md files
- Verified plugin registry
- One-click install via MCP/Skill system
- Rating and review system

### 3. Agent Memory Hierarchy
```
Short-term: Current task context (CarpAI: token_optimizer.rs)
Medium-term: Session memory (CarpAI: session_store)
Long-term: Project knowledge base (CarpAI: sirchmunk + indexing)
```

### 4. Command Pattern (For CarpAI CLI)
```
AutoGPT commands → CarpAI equivalents:
/analyze → carpai analyze
/execute → carpai run
/review → carpai review
/deploy → carpai deploy
```

## Integration Plan
- Plugin market: v2.0 Skill registry with community submissions
- Task templates: Pre-built skill configurations for common workflows
- Benchmark suite: AutoGPT-style agent evaluation (CarpAI already has benchmarks)
