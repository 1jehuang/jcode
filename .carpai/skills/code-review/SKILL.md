---
name: code-review
description: Systematic code review — check correctness, safety, performance, readability, and test coverage.
allowed-tools: bash, read, grep, cargo-check, cargo-clippy, cargo-test
version: "1.0"
category: review
---

# Code Review — Systematic Checklist

## 1. Correctness
- Does it handle edge cases (null, empty, large input)?
- Are error paths handled explicitly?
- Is the logic provably correct?

## 2. Safety
- No `unwrap()`/`expect()` without safety comment
- No unsafe blocks without invariant documentation
- No race conditions in async/concurrent code

## 3. Performance
- No O(n²) where O(n log n) is possible
- No unnecessary allocations in hot paths
- Cache-aware where appropriate

## 4. Readability
- Names describe intent, not implementation
- Functions ≤ 100 lines
- Comments explain WHY, not WHAT

## 5. Test Coverage
- Happy path + edge cases tested
- Failure modes tested
- Regression test for this bug (if applicable)
