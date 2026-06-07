---
name: refactor
description: Safe refactoring — improve code structure without changing behavior. Extract, move, rename, simplify.
allowed-tools: bash, read, write, grep, cargo-check, cargo-test
version: "1.0"
category: development
---

# Refactor — Safe Code Restructuring

## Principles
- **Behavior preserved**: tests pass before AND after every change
- **One change at a time**: each commit does exactly one refactoring
- **Compile after each step**: never refactor in broken state
- **Extract before modify**: move code first, then change it

## Workflow
1. Ensure all tests pass: `cargo test`
2. Make one structural change (extract function, move module, rename)
3. Compile: `cargo check`
4. Run tests: `cargo test`
5. Commit with `refactor: <description>`
6. Repeat until clean

## Anti-patterns
- ❌ Refactoring AND adding features in same commit
- ❌ "I'll fix the tests later"
- ❌ Large-scale rewrites without intermediate checkpoints
