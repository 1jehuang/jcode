---
name: deployment
description: Safe deployment workflow — CI checks, staging verification, canary rollout, monitoring, rollback plan.
allowed-tools: bash, cargo-check, cargo-test, git
version: "1.0"
category: deploy
---

# Deployment — Safe Release

## Checklist
1. **CI Green**: All tests pass, clippy clean, fmt check passed
2. **Version Bump**: `Cargo.toml` version updated per semver
3. **Changelog**: `CHANGELOG.md` updated with changes
4. **Staging**: Deploy to staging first, run smoke tests
5. **Canary**: Roll out to 10% traffic, monitor for 15 min
6. **Full Rollout**: Deploy to all instances
7. **Monitor**: Watch error rates, latency, resource usage
8. **Rollback Plan**: Document exact commands to revert

## Commands
```bash
cargo check --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
cargo fmt --all -- --check
git tag v$(cargo read-version)
```

## Rules
- Never deploy on Friday
- Always have a tested rollback plan
- Monitor for at least 30 minutes after full rollout
