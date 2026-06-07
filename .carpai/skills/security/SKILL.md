---
name: security
description: Security audit — check for vulnerabilities, input validation, auth bypass, data exposure, and dependency CVEs.
allowed-tools: bash, read, grep, cargo-audit, cargo-check
version: "1.0"
category: security
---

# Security Audit

## Checklist
1. **Input Validation**: All user input sanitized? SQL injection? XSS?
2. **Authentication**: JWT expiry checked? API keys validated?
3. **Authorization**: Every endpoint checks permissions?
4. **Secrets**: No hardcoded keys/tokens/passwords in code?
5. **Dependencies**: `cargo audit` — any known CVEs?
6. **Data Exposure**: Error messages leak internal state? PII in logs?
7. **Rate Limiting**: API endpoints protected from abuse?

## Commands
```bash
cargo audit                    # CVE check
grep -rn "unwrap()" src/       # Potential panics in auth paths
grep -rn "TODO" src/auth/      # Incomplete auth
grep -rn "password\|secret\|token\|key" src/ --include="*.rs"
```
