---
name: tdd
description: Test-Driven Development — write tests first, then implement. Red → Green → Refactor cycle.
allowed-tools: bash, read, write, grep, cargo-test
version: "1.0"
category: verification
---

# TDD — Red-Green-Refactor

## Cycle

1. **RED**: Write a failing test that defines the expected behavior
2. **GREEN**: Write minimal code to make the test pass
3. **REFACTOR**: Clean up code while tests stay green

## Rules
- Never write implementation before the test
- Each test must fail before implementation
- Run full test suite after each change
- If a test is hard to write, the API is wrong — redesign

## Verification
```bash
cargo test  # Must pass all tests after GREEN phase
cargo clippy -- -D warnings  # Clean up after REFACTOR
```
