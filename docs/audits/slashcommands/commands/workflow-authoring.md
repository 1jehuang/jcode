# `/workflow-authoring`

Claude commands: /workflow-authoring
Parity: Missing dynamic-workflow authoring API

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) and [workflow guide](https://code.claude.com/docs/en/workflows) describe a bundled skill loading script API, resume behavior, quality patterns, and examples. Claude normally loads it before writing a workflow script. Requires dynamic workflows enabled and 2.1.248 or later. It is reference loading, not immediate execution of a saved workflow.

## Jcode equivalent and handler

No same-name core entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode's [`ScheduleTool`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/ambient.rs:714), swarm, and todo tools offer orchestration, but do not establish Claude's resumable workflow-script API.

## Parity classification

Missing authoring reference for an incompatible/unestablished workflow runtime.

## Import recommendation

Define a Jcode workflow execution and persistence contract before porting authoring examples. Document cancellation, resume checkpoints, subprocess ownership, and publication.

## Acceptance scenarios

Create a fixture workflow, pause after a checkpoint, restart the host, resume without repeating a completed side effect, and cancel children deterministically. Loading documentation must not run the script.

## Confidence, unknowns, and evidence

High for documented gate, medium for architecture comparison. No workflow script ran.
