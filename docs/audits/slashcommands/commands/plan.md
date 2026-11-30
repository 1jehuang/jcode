# `/plan`

Claude commands: /plan
Parity: Prompt overlap with enforcement gap

## Claude behavior, version, and gates

The [command reference](https://code.claude.com/docs/en/commands#all-commands) says `/plan [description]` enters plan permission mode and optionally starts that task. [Permission rules](https://code.claude.com/docs/en/permissions#hook-approvals-in-plan-mode) still constrain non-read-only calls. A hook or mod cannot simply approve an edit while plan mode remains active. Plan approval or a mode switch changes that boundary.

## Jcode equivalent and handler

[`parse_plan_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:11) accepts a goal. [`build_plan_prompt`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:27) instructs the model to read only, emit a `plan` fenced block, stop, and convert the plan to todos after approval. [`handle_plan_command_local`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:64) starts or interrupts into a synthetic user turn. The inspected handler does not install a tool-level read-only permission mode.

## Parity classification

Prompt-workflow overlap with an enforcement gap. A comment saying it never edits is not evidence that edits are technically impossible.

## Import recommendation

Add a session planning state enforced at the tool boundary, with an explicit approved transition. Keep the plan card and todo conversion.

## Acceptance scenarios

While planning, attempt Edit, Write, a writing shell command, and a writing MCP call. Verify the declared policy actually blocks or prompts before each action. Read-only inspection must work. Approving one plan must not approve a different queued plan.

## Confidence, unknowns, and evidence

High for the local prompt path and the documented Claude distinction. No model behavior or permission transition was exercised.
