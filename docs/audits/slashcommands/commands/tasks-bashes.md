# `/tasks`, `/bashes`

Claude commands: /tasks /bashes
Parity: Substantial task UI overlap

## Claude behavior, version, and gates

The [2.1.332-era reference](https://code.claude.com/docs/en/commands#all-commands) describes a current-session background-work manager, including completed subagents. `/bashes` is an alias. `/tasks` can run while Claude is responding. This differs from the task checklist, which `Ctrl+T` toggles.

## Jcode equivalent and handler

[`handle_info_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1726) opens [`open_tasks_dialog`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tasks_dialog.rs:66). Its snapshot combines session shell events with swarm members, reads bounded output tails, and refreshes once per second. [`stop_task_offline`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tasks_dialog.rs:135) can cancel local shells offline but requires a server for other targets. This is actual task-management UI, not a prompt.

## Parity classification

Substantial functional overlap. `/bashes` alias is absent from the inspected registry. Completed-agent retention and remote-host output retrieval need explicit comparison.

## Import recommendation

Add the alias and define task retention consistently across local, shared-server, and SSH sessions. Preserve separate todo and background-work views.

## Acceptance scenarios

Start an isolated shell and worker, open the dialog during another turn, inspect output, cancel only the selected task, and reopen after completion. In SSH mode, output paths must resolve on the execution host and never read a same-named laptop file.

## Confidence, unknowns, and evidence

High for dispatch and snapshot composition, medium for end-to-end parity. No background task was executed for this audit. Official [background behavior](https://code.claude.com/docs/en/interactive-mode#background-bash-commands) supplies the second Claude evidence path.
