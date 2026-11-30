# /ultraplan

Claude commands: /ultraplan
Parity: Removed public command, related local planning

## Claude contract and gates

The current [command reference](https://code.claude.com/docs/en/commands.md) explicitly marks `/ultraplan <prompt>` removed and recommends plan mode. Historically it sent a planning task to a cloud session for browser review. Do not recommend implementing a removed public workflow from an old registry record.

## Installed evidence

The artifact agent's [registry members](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json:808) retains a 2.1.332 local-jsx controller with claude-ai availability, `isEnabled:()=>jce()` and a cloud-plan description. [Focused excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json:33) separately retain an upsell record. These packaged declarations coexist with removed current documentation. They establish retained code, not a supported working command. The `jce` gate and cloud launch were not evaluated.

## Jcode implementation and bounded comparison

[Plan parser](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:11) accepts `/plan` and a goal. [Plan prompt](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:27) forbids edits/git mutation, requests a rendered plan card and stops for approval. [Local launch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_plan.rs:66) queues or starts a local planning turn. Exact ultraplan search in TUI command files and base skill registry found no dedicated route. Local planning does not reproduce historical browser cloud review.

## Import recommendation and acceptance scenarios

Keep `/plan`. Consider saved reviewable plan versions and structured approval handoff independently of the removed name.

- Planning produces no source or git writes.
- Approval applies to an identified plan version before execution.
- A cloud outage does not block local planning.

## Unknowns

Whether any account can still invoke retained ultraplan code is unresolved. Public removal is explicit. No cloud planning task was launched.
