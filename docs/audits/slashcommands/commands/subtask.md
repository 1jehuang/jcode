# `/subtask`

Claude commands: /subtask
Parity: Partial worker launch

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes a forked background subagent inheriting full conversation and returning its result to the parent. It is unavailable when agent view is off, where `/fork` uses the older forked-subagent behavior instead. Installed declaration at byte 320224087 loads a dedicated handler and evaluates `!Ol()` for enablement. The helper's name alone does not explain the gate.

## Jcode equivalent and handler

[`launch_manual_subagent`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_manual_subagent.rs:5) makes `/subagent` a real tool invocation with prompt, type, model, and session ID, saves its tool event, and executes through the registry. Jcode also has swarm coordination. Full-context inheritance must be checked separately from this call structure.

## Parity classification

Partial worker-launch parity, different context and lifecycle contracts.

## Import recommendation

Add a clear full-context fork option or `/subtask` wrapper and label its context inheritance, tool restrictions, report-back behavior, and cancellation scope.

## Acceptance scenarios

A child must recover a fact present only in earlier conversation, report once to its parent, survive the parent taking another turn, and remain separately cancellable.

## Confidence, unknowns, and evidence

High for launch path and documented Claude behavior. Context completeness was not runtime-tested. Installed declaration is in [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json).
