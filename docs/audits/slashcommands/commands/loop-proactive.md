# `/loop`, `/proactive`

Claude commands: /loop /proactive
Parity: Partial scheduling capability

## Claude behavior, version, and gates

The [scheduling guide](https://code.claude.com/docs/en/scheduled-tasks) describes a bundled prompt skill. Interval plus prompt runs on a fixed schedule. Prompt alone self-paces. Bare invocation uses maintenance guidance or project/user `loop.md`. It requires an open local session and an awake machine, unlike cloud tasks. Scheduled skill invocations obey model-invocation restrictions. Resume can restore schedules with documented exceptions. `/proactive` is the alias.

## Jcode equivalent and handler

No built-in `/loop` in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`ScheduleTool`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/ambient.rs:714) schedules independent future work using timestamps or minutes. Auto-poke and overnight workflows are separate continuation mechanisms, not proof of a recurring loop contract.

## Parity classification

Missing bundled repeat workflow, adjacent scheduling tools.

## Import recommendation

Define recurring vs one-shot scheduling, session lifetime, restart behavior, cancellation, and overlap before adding a loop skill. Do not implement a busy polling conversation.

## Acceptance scenarios

Run a fixture prompt at a short test interval, verify no overlapping turn, cancel and resume deterministically, and prevent disabled skills from executing at scheduled fire time.

## Confidence, unknowns, and evidence

High for documented distinction, medium for equivalent scheduler behavior. No schedule was created.
