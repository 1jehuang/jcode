---
name: workflow
description: Complete engineering workflow — design → plan → implement → test → review → deliver. End-to-end process for feature development.
allowed-tools: bash, read, write, cargo-check, cargo-clippy, cargo-test, git
version: "1.0"
category: workflow
---

# Workflow — Full Engineering Cycle

## Phases

### 1. Design
- Clarify requirements with `grill-me`
- Write PRD with `prd` if needed
- Design API with `api-design`

### 2. Plan
- Break down into tasks (each ≤ 1 file change)
- Estimate effort (S/M/L)
- Identify dependencies between tasks

### 3. Implement
- One task at a time
- TDD with `tdd` skill
- Generate code with `generate-code`

### 4. Test
- Write tests with `write-tests`
- Run full suite: `cargo test --all-targets`

### 5. Review
- Code review with `code-review` checklist
- Architecture review with `improve-codebase`
- Security audit with `security`

### 6. Deliver
- Update docs with `documentation`
- Generate changelog
- Deploy with `deployment`

## Rules
- Each phase must complete before starting next
- Commit after each phase
- Never skip testing or review phases
