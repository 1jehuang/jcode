# Everything Claude Code — CarpAI Adaptation
Source: affaan-m/everything-claude-code (165K stars)
License: MIT
Adapted: 2026-06-09

## Key Patterns Absorbed

### 1. Agent Hierarchy
- **Orchestrator Agent**: High-level planning and task delegation
- **Worker Agents**: Specialized sub-agents for specific tasks
- **Review Agent**: Code quality and security review
- All agents use shared MCP context

### 2. Command Patterns
- `/review` — Trigger comprehensive code review with quality gates
- `/deploy` — Execute deployment pipeline with rollback capability
- `/analyze` — Deep code analysis with complexity scoring
- `/migrate` — Database/schema migration with verification

### 3. Quality Rules
- All PRs must pass: cargo check + clippy + test + format
- Commit messages follow conventional commits format
- No `unwrap()` in production paths
- All unsafe code must document safety invariants

### 4. MCP Integration
- GitHub: PR review, issue tracking, release management
- GWS: Gmail/Drive/Docs for documentation and communication
- OCR: Code review with deterministic rules + LLM
- SonarQube: Quality gate enforcement (v2.0)
- MeterSphere: Automated test execution (v2.0)

### 5. Multi-Agent Workflow
```
Orchestrator
  ├── Analyzer Agent: reads codebase, identifies affected files
  ├── Coder Agent: generates changes with tests
  ├── Reviewer Agent: validates changes against rules
  └── Deployer Agent: executes deployment pipeline
```
