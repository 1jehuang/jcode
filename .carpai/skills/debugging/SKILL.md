---
name: debugging
description: Systematic debugging workflow — reproduce, log, bisect, fix. Use structured logging and interactive debugging tools.
allowed-tools: bash, read, grep, cargo-check, cargo-test, git-log
version: "1.0"
category: debugging
---

# Debugging — Systematic Approach

## Workflow
1. **Reproduce reliably**: Write exact steps to trigger the bug
2. **Add logging**: `tracing::debug!()` at key decision points
3. **Bisect**: `git bisect` to find the breaking commit
4. **Minimize**: Reduce to smallest reproduction case
5. **Fix root cause**: Not the symptom
6. **Add regression test**: Ensure it never returns

## Logging Levels
```rust
tracing::error!("Critical failure: {}", e);   // Always log
tracing::warn!("Unexpected state: {}", x);     // Potential issues
tracing::info!("Processing request {}", id);   // Key events
tracing::debug!("Intermediate value: {:?}", v); // Debug details
tracing::trace!("Loop iteration {}", i);       // Very verbose
```

## Tools
```bash
RUST_LOG=debug cargo run       # Enable debug logging
cargo test -- --nocapture      # Show test output
git bisect start HEAD v1.0      # Find breaking commit
```
