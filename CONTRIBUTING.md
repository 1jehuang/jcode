# Contributing to CarpAI

## Development Setup
```bash
git clone https://github.com/carpai/carpai
cd carpai
cargo build --no-default-features --features server-team
cargo test -p carpai-tool-core --test stress_test
```

## Code Style
- Rust edition 2024
- `cargo fmt` before commit
- `cargo clippy` clean for your changes
- 80-column comments, 120-column code

## Commit Convention
`type: description`
- `feat:` new feature
- `fix:` bug fix
- `docs:` documentation
- `test:` adding tests
- `refactor:` code restructuring

## Pull Request
1. Fork & branch from `master`
2. Add tests for new functionality
3. Ensure `cargo check` and `cargo test` pass
4. Request review from @carpai/core

## Security
Report vulnerabilities to security@carpai.ai
