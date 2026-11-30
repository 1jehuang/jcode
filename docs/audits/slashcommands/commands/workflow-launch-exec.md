# `/workflow-launch-exec`

Claude commands: /workflow-launch-exec

Parity: conditional

The installed hidden local member at binary byte offset **320237818** executes a server-launched workflow handoff, with its description specifically naming `workflow_launch` event sessions. It supports noninteractive execution, disables model invocation, and loads `chunk-g5dygt8n.js`. It is a distinct object from `__remote-workflow`. See [registry evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) and the [dispatcher analysis](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md).

No matching Jcode spelling appeared in the bounded registry/dispatcher search. Existing [remote command dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:284) establishes remote/local routing, but does not prove an equivalent event-driven workflow launcher.

Import only after defining the handoff event schema and ownership lifecycle. Acceptance should reject an event intended for another session, handle duplicate delivery without duplicate execution, preserve failure diagnostics, and distinguish a missing launcher from a completed workflow. The lazy Claude handler and its event-validation behavior remain uninspected. Confidence is high for declaration and registry membership, low for execution semantics. No handoff or workflow was executed.
