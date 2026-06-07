---
name: write-tests
description: Generate comprehensive tests — unit tests, integration tests, property-based tests, and snapshot tests. Cover happy path, edge cases, and error paths.
allowed-tools: bash, read, write, cargo-test
version: "1.0"
category: testing
---

# Write Tests

## Coverage Targets
- **Unit tests**: Every `pub fn` with ≥1 test
- **Edge cases**: null, empty, max, min, boundary, overflow
- **Error paths**: test that errors are returned correctly
- **Property tests**: for pure functions, use `proptest`

## Test Template (Rust)
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_<function>_happy_path() {
        let result = my_function(valid_input);
        assert_eq!(result, expected);
    }

    #[test]
    fn test_<function>_empty_input() {
        let result = my_function("");
        assert!(result.is_err());
    }

    #[test]
    fn test_<function>_edge_case() {
        let result = my_function(MAX_VALUE);
        assert!(result.is_ok());
    }
}
```

## Rules
- Tests must be deterministic (no random unless seeded)
- No tests that depend on external services (mock them)
- Test names describe scenario: `test_<fn>_<scenario>_<expected>`
