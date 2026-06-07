---
name: improve-codebase
description: Architecture improvement — identify structural issues (god files, circular deps, tight coupling) and propose incremental refactoring plan.
allowed-tools: bash, read, grep, cargo-check, cargo-modules
version: "1.0"
category: architecture
---

# Improve Codebase Architecture

## Health Checks
1. **File sizes**: Any file > 800 LOC? Split into modules.
2. **Circular deps**: `cargo modules structure` — any cycles?
3. **Module cohesion**: Does each module have one clear responsibility?
4. **Dependency depth**: Deep dependency chains (>5 levels)?
5. **Dead code**: `cargo deadcode` or grep for unused items
6. **Test coverage**: Which modules have <50% coverage?

## Improvement Patterns
- **Extract Module**: Move related functions to new file
- **Split God File**: Break >800 LOC file into focused sub-modules
- **Introduce Trait**: Abstract away concrete dependency
- **Remove Middleman**: Inline pass-through functions
- **Consolidate Duplicates**: Merge near-identical code

## Process
1. Run health checks, identify top 3 issues
2. Propose fix for each issue (with before/after)
3. Execute one fix at a time, verify with `cargo check`
4. Report metrics before and after
