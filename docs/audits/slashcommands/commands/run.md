# `/run`

Claude commands: /run
Parity: Missing bundled workflow with tool overlap

## Claude behavior, version, and gates

The [skills guide](https://code.claude.com/docs/en/skills#run-and-verify-your-app) classifies `/run` as a bundled prompt skill that launches and drives a project app. It can infer build/launch steps or follow a recorded project skill. Browser, CLI, server, and TUI projects need different observation methods. Loading the prompt does not prove the app ran successfully.

## Jcode equivalent and handler

No core `/run` in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode has [`bash`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/bash.rs:854), [`browser`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/browser.rs), and [skill loading](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs). The terminal `jcode run` subcommand is headless agent invocation, not this slash workflow.

## Parity classification

Missing bundled orchestration, reusable execution tools.

## Import recommendation

Ship a project-launch skill with explicit readiness and observation criteria, owned-process cleanup, and isolation for synthetic sessions.

## Acceptance scenarios

Launch a fixture app from a clean environment, observe a real interaction, report readiness failures accurately, and stop only its owned processes. Passing tests alone must not count as app validation.

## Confidence, unknowns, and evidence

High for official prompt classification and bounded route absence. No application was launched.
