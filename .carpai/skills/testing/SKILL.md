---
name: testing
description: Write and improve tests — unit tests, integration tests, and test coverage analysis. Follow Arrange-Act-Assert pattern.
allowed-tools: bash, read, write, cargo-test, cargo-tarpaulin
version: "1.0"
category: testing
---

# Testing — Write Better Tests

## AAA Pattern
```
Arrange  — set up test data and state
Act      — call the function under test
Assert   — verify the result
```

## Types
- **Unit**: single function, no I/O, fast (<1ms)
- **Integration**: multiple modules, may use test DB/mock
- **E2E**: full system, real services, slow but thorough

## Rules
- One assert per test concept (not per line)
- Test edge cases: empty, null, max, min, boundary
- Test error paths, not just happy path
- Name tests: `test_<function>_<scenario>_<expected>`
- Remove flaky tests or fix them immediately
