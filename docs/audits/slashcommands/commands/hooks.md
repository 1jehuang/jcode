# `/hooks`

Claude commands: /hooks
Parity: Partial execution compatibility

## Claude behavior, version, and gates

The [command catalog](https://code.claude.com/docs/en/commands#all-commands) says this views hook configurations. The [hook reference](https://code.claude.com/docs/en/hooks) separately establishes execution: command, HTTP, MCP, prompt, and agent handlers receive event context and may block where the event allows it. Do not confuse viewing the menu with running a hook. Version 2.1.332 adds `PreSkillShellCommand`, which may refuse inline shell expansion before a skill loads. Older versions cannot safely consume that event as though supported.

## Jcode equivalent and handler

No `/hooks` UI route was found in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Runtime hooks exist in [`hooks.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/hooks.rs:618), including pre-tool gates and post-tool feedback. [`plugin_hooks.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/hooks/plugin_hooks.rs:26) maps session start/end and pre/post tool events. Its parser reports unsupported events and supports synchronous command hooks, not the full Claude handler family.

## Parity classification

Partial execution compatibility, missing inspection command and many event/handler types.

## Import recommendation

Add an effective-hook inspector showing source, event, matcher, timeout, blocking effect, and unsupported entries. Expand the lifecycle only with explicit failure semantics.

## Acceptance scenarios

A pre-tool deny must prevent execution and preserve its reason. Unsupported HTTP or async hooks must produce a diagnostic. Disabling a plugin must remove its hooks. A skill's inline shell must not execute merely because discovery read its file.

## Confidence, unknowns, and evidence

High for inspected parser boundaries. No user hooks were read or executed. Full cross-event parity remains untested.
