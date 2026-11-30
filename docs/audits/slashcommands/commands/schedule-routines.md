# `/schedule`, `/routines`

Claude commands: /schedule /routines
Parity: Partial scheduling capability

## Claude behavior, version, and gates

The [cloud scheduled-task guide](https://code.claude.com/docs/en/routines) documents conversational create/update/list/run and recent-run diagnosis. Available on Pro, Max, Ultra, Team, and Enterprise. Tasks persist in the account and run without the local machine. GitHub event setup from CLI requires 2.1.225, run-history analysis 2.1.227. Custom cron more frequent than hourly is rejected. GitHub repository access and cloud environment configuration are separate prerequisites.

## Jcode equivalent and handler

No `/schedule` slash handler in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`ScheduleTool`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/ambient.rs:756) supports create/list/cancel of future work with resume/spawn/ambient targets, driven by Jcode's scheduler. That does not establish account-hosted recurring execution with GitHub triggers and cloud run history.

## Parity classification

Partial scheduling capability, missing cloud-routine command and hosting contract.

## Import recommendation

Expose local scheduling first with explicit host and daemon-lifetime requirements. Add cloud routines only when backend persistence and run history exist.

## Acceptance scenarios

Schedule one isolated task, restart its daemon, inspect execution history, cancel before fire, and prove which host runs it. A cloud claim requires successful execution while the originating machine is off.

## Confidence, unknowns, and evidence

High for inspected tool schema and official cloud distinction. No background job or cloud task was created.
