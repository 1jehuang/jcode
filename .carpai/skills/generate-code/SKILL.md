---
name: generate-code
description: Generate code from specification — scaffold new modules, structs, traits, and implementations following project conventions.
allowed-tools: bash, read, write, grep, cargo-check
version: "1.0"
category: development
---

# Generate Code

## Process
1. **Read conventions**: Check existing code style in nearby files
2. **Plan structure**: List files, modules, types before writing
3. **Scaffold**: Create empty structs/traits with doc comments
4. **Implement**: Fill in logic, one function at a time
5. **Register**: Add `pub mod` in parent, re-export if needed
6. **Verify**: `cargo check` after each file

## Rust Conventions (CarpAI)
- Edition: 2024
- Module naming: snake_case
- Type naming: CamelCase
- Derives: Debug, Clone, Serialize, Deserialize as needed
- Errors: `thiserror::Error` enum per module
- Doc comments: `///` on all `pub` items

## Rules
- Match existing code style exactly (not your preference)
- Register module in `lib.rs` / `mod.rs` immediately
- Add `#[cfg(test)] mod tests` block with at least one test
