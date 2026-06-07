---
name: documentation
description: Generate and update documentation — inline doc comments, README, API docs, and architecture decision records.
allowed-tools: bash, read, write, grep, cargo-doc
version: "1.0"
category: documentation
---

# Documentation

## Types
- **Doc comments** (`///`): Every public API must have doc with example
- **README.md**: Project overview, quick start, architecture diagram
- **ADRs** (`docs/adr/`): Architecture Decision Records for key choices
- **API docs**: OpenAPI/Swagger for REST, protobuf comments for gRPC

## Doc Comment Template
```rust
/// Brief one-line summary.
///
/// Longer description of behavior, edge cases, and guarantees.
///
/// # Examples
/// ```
/// let result = my_function(input);
/// assert_eq!(result, expected);
/// ```
///
/// # Errors
/// Returns `MyError` when <condition>.
///
/// # Panics
/// Panics if <condition>.
```

## Rules
- Update docs in the same commit as code changes
- Every `pub fn` must have `///` doc comment
- README must have a working quick-start that a new dev can follow
