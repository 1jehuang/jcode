# `/send-to-project`

Claude commands: /send-to-project

Parity: conditional

Two shipped paths share this spelling. The main registry's local object at byte offset **319524046** uses symbolic `gmn`, supports project-name/ID completion, does not support noninteractive invocation, checks `kbr`, and hides when `!eso()`. A separately registered bundled prompt also uses `gmn`, with account/project guidance. See [registry members](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) and [bundled registrations](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json). Which object wins depends on the combined command ordering and gates. The audit did not send a message.

No matching Jcode name appeared in the bounded registry/dispatcher search. Jcode can transfer a session locally through [commands.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:366), but that does not publish a message to a Claude Project.

Import as an explicit outbound integration, with a destination preview and message preview. Acceptance should distinguish a local handoff from a remote post, reject inaccessible destinations, avoid duplicate delivery on retry, and report a provider receipt. Confidence is high for both static routes and low for unresolved live precedence. No message was sent.
