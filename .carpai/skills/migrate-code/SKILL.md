---
name: migrate-code
description: Safe code migration — upgrade dependencies, language edition, or API breaking changes with systematic verification.
allowed-tools: bash, read, write, grep, cargo-check, cargo-test, cargo-update
version: "1.0"
category: development
---

# Migrate Code — Safe Upgrades

## Process
1. **Audit**: List all breaking changes in target version
2. **Branch**: Create `migrate/<target>` branch
3. **Update deps**: `cargo update` or manual version bump
4. **Fix compile errors**: One crate at a time, compile after each
5. **Run tests**: Full test suite after all fixes
6. **Review diff**: Check for unintended changes
7. **Merge**: Only when CI is fully green

## Common Migrations
- Rust edition: 2021 → 2024
- Tokio 0.x → 1.x
- Axum 0.6 → 0.8
- SQLx 0.7 → 0.8
- serde API changes

## Rules
- Migrate one dependency at a time
- Never mix migration + feature work in same commit
- Always run `cargo test --all-targets` before merging
