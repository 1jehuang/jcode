# `/memory`

Claude commands: /memory
Parity: Different semantics

## Claude behavior, version, and gates

The [current catalog](https://code.claude.com/docs/en/commands#all-commands) describes editing `CLAUDE.md`, toggling auto memory, and viewing auto-memory entries. The [memory guide](https://code.claude.com/docs/en/memory) distinguishes instruction files from model-written memory. Direct `AGENTS.md` support requires 2.1.277 or later and is unavailable in some session configurations. It is not a universal replacement for `CLAUDE.md`.

## Jcode equivalent and handler

[`commands.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1801) handles `/memory [on|off|status]` as a session memory-feature toggle. It does not open an instruction-file editor. [`prompt.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/prompt.rs:1038) loads `AGENTS.md` from project ancestry and the user's global file. [`agent.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/agent.rs:353) captures bootstrap instructions as a stable session snapshot.

## Parity classification

Same-name partial overlap, with different storage and editing semantics.

## Import recommendation

Keep the toggle and add explicit instruction-file and stored-memory views. Show provenance and distinguish a live disk file from the session's captured instructions.

## Acceptance scenarios

Toggle memory without rewriting project instructions. Edit an instruction file, show whether it applies now or next session, resume with the expected snapshot, and remove one stored memory without deleting unrelated entries.

## Confidence, unknowns, and evidence

High for handler behavior and instruction snapshot design. No personal memory files were inspected. Automatic-memory retrieval quality is outside this command comparison.
