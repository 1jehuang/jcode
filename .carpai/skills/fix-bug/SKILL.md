---
name: fix-bug
description: Fix a bug systematically — reproduce, understand, minimal fix, regression test, verify no side effects.
allowed-tools: bash, read, write, grep, cargo-check, cargo-test, git-log
version: "1.0"
category: debugging
---

# Fix Bug — Systematic Repair

## Process
1. **Understand**: Read the bug report — what happened vs what should happen
2. **Reproduce**: Write a test that fails because of the bug
3. **Diagnose**: Use `diagnose` skill to find root cause
4. **Fix**: Make minimal change that makes the test pass
5. **Regression check**: Verify no other tests broke
6. **Commit**: `fix: <concise description>`

## Commit Message Format
```
fix: <what was broken> → <what it does now>

Root cause: <brief explanation>
Reproduction: <how to trigger the bug>
Verification: cargo test -- <test_name>
```

## Rules
- Always add a regression test
- Fix root cause, not symptom
- One fix per commit (don't bundle unrelated fixes)
- Verify the fix on the original reproduction case
