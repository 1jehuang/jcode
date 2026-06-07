---
name: diagnose
description: Structured bug diagnosis — reproduce, isolate, root-cause, fix, verify. Never guess the cause.
allowed-tools: bash, read, grep, cargo-check, cargo-test, git-log
version: "1.0"
category: debugging
---

# Diagnose — Structured Bug Investigation

## Process

1. **Reproduce**: Write a minimal reproduction case
2. **Isolate**: Bisect to find the exact commit/line that introduced the bug
3. **Root Cause**: Understand WHY it fails, not just WHERE
4. **Fix**: Make the minimal change that addresses root cause
5. **Verify**: Run the reproduction case + full test suite

## Anti-patterns
- ❌ "It should work now" without running the reproduction
- ❌ Fixing symptoms instead of root cause
- ❌ Guessing without git-bisect or log analysis
- ❌ Fixing without adding a regression test

## Tools
```bash
git bisect start HEAD <known-good-commit>
cargo test -- <failing-test>
grep -rn "<error-pattern>" src/
```
