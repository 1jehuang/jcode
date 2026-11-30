# `/export`

Claude commands: /export
Parity: missing

Claude exports the current conversation as plain text. `/export <filename>` writes directly, refusing an existing destination since 2.1.327. Bare invocation opens a clipboard/file dialog. Plain text export is a user-facing rendering contract, not simply a link to the persistence format.

Jcode's [transcript handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1505) resolves the stored session path, attempts a save for a local active session, and opens that file or prints its path. It accepts only `/transcript` and `/transcript path`. This does not serialize a plain text export or implement overwrite protection at a caller-selected destination. The examined registry/dispatcher contains no `/export` handler.

Parity is **missing**, with a related different-name storage inspection tool. Add `/export [filename]` using a shared transcript renderer, create-new file semantics, and an explicit selection of visible versus full history. Keep stored session internals separate from an export intended for sharing.

Acceptance should export messages, tool results, code fences, Unicode, a compacted session, and a rewound session. An existing destination must remain byte-for-byte unchanged. Handle permission failures and SSH without opening a laptop-local path. Verify the text contains the intended transcript and no credential fields.

Confidence is high for local parser behavior and current documentation. Export fidelity is a proposed requirement, not a tested implementation. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public 2.1.327 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21327).
