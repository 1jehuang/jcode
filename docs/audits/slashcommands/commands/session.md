# `/session`

Claude commands: /session, /remote

Parity: partial

Claude's installed UI object at byte offset **319525467** describes showing a cloud-session URL and QR code. It owns alias `remote`, is enabled by `Fn()`, and is hidden unless `RH("fanout")`. It requires Ink. This is a conditional cloud-session presentation command, not an ordinary saved-session picker. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json).

Jcode's `/session` aliases `/sessions` and `/resume`, opening the saved-session picker in [commands.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:1659). Its separate `/remote` means reaching the current session from another machine, as registered in [state_ui_input_helpers.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:96). Both names already have local meanings.

Import suggestion: place a current-session remote link or QR action within Jcode's remote workflow. Reassigning `/session` would break existing navigation. Acceptance should identify the correct active remote endpoint, distinguish connection from exposure, avoid stale links after restart, and preserve `/resume` behavior. No remote session was exposed here. Confidence is high for declarations and Jcode routes, while Claude's live gate values and link lifecycle remain unknown.
