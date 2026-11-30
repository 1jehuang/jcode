# `/exit` and `/quit`

Claude commands: /exit /quit
Parity: different-name, partial

Claude exits the CLI, with `/quit` as an alias. In an attached background session, exit detaches the terminal while the job keeps running. This lifecycle distinction matters more than the spelling.

Jcode publicly registers `/quit`, and [connected-remote key handling](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:566) handles it. [Remote authentication cancellation](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_remote.rs:473) accepts both `/quit` and `/exit` and sets the quit flag. That special auth branch does not prove that `/exit` works during ordinary sessions. The normal lifecycle and server ownership must be checked separately before calling either product equivalent.

Parity is **different-name/partial**. Add `/exit` to the normal registered quit route if compatibility is wanted. Document client detach versus session cancellation and daemon shutdown independently. Preserve active background work unless the user selected a stop operation.

Acceptance should invoke each name while idle, streaming, in auth, and attached to background work. The client should exit or detach as promised, persist recoverable session state, and avoid killing unrelated sessions or the shared daemon. Use a private socket and task-owned home. No live session was exited here.

Confidence is high for the cited special paths and public registration, limited for the full normal local lifecycle until a runtime check. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [background attachment](https://code.claude.com/docs/en/agent-view#attach-to-a-session), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
