# Shared protocol facade extraction

The former 1,078-line `crates/jcode-protocol/src/lib.rs` now registers focused payload modules and preserves public root imports. `pub mod command` remains available. Existing wire definitions, aliases and protocol tests were not changed by this extraction.

| Module | Responsibility | Compatibility contract |
| --- | --- | --- |
| `history.rs` | History payloads, borrowed message views and streaming fingerprints | Preserve FNV constants, field ordering, separators and image metadata hashing |
| `auth_identity.rs` | Provider identities and credential-change notices | Transparent identity serialization and redacted OAuth email Debug |
| `swarm_status.rs` | Swarm discovery, lifecycle, tool activity and runtime snapshots | Preserve serde defaults, omitted fields and hidden tool correlation IDs |
| `plan_status.rs` | Durable graph summaries | Use shared readiness algorithms and checkpoint failure reasons |
| `transport.rs` | Request IDs, control classification and newline JSON encoding | Preserve legacy bare `set_route` decoding and reusable buffer behavior |

The remaining facade contains the small input/usage DTOs, recovery alias, wire helper imports and explicit reexports. New modules use explicit dependencies. The existing `wire.rs` parent-scope imports remain supported without expanding this task into its separate extraction.

`SwarmMemberRuntime::is_empty` is crate-visible so the unchanged root protocol tests can still check omission behavior after the move. It does not become external public API.

A separately coordinated policy change adds `SetPlanningMode`. Its request ID arm lives in `transport.rs`. The focused `planning_mode_tests.rs` checks enabled and disabled JSON frames, ID preservation and the attached-session requirement. Duckling owns the wire variant and application handling.

Reviewed ownership and dependency records are in `architecture/protocol-ownership.json`. Module declarations are marked explicitly rather than counted as execution edges. The fragment grants no legacy size exemption.

Validation is pending the shared Cargo queue. The required command is `cargo test --locked -p jcode-protocol`. Existing tests cover deterministic fingerprints, OAuth redaction, runtime defaults, legacy route decoding, frame encoding and native command compatibility.
