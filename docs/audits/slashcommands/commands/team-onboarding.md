# `/team-onboarding`

Claude commands: /team-onboarding
Parity: Missing synthesis workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes Markdown guidance derived from 30 days of sessions, commands, and MCP use. Team/Enterprise claude.ai subscribers also receive a share link. Installed prompt registration at 319541705 requires a workspace, disables model self-invocation, applies `allow_team_onboarding`, and gathers usage before assembling the prompt. A feature-configured window is bounded to 1 through 365 days, so 30 days is a documented default, not an immutable implementation constant.

## Jcode equivalent and handler

No core route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode's skill loader and session-search tools can support a custom workflow, but do not establish an account-backed onboarding share service.

## Parity classification

Missing bundled synthesis and sharing workflow.

## Import recommendation

Offer a local-only draft with an explicit history window and secret filtering first. Shared links require a separate reviewed publishing contract.

## Acceptance scenarios

Use fixture sessions from two projects and redact private paths, credentials, and unrelated history. Show the chosen time window and sources. Generating the draft must not publish it.

## Confidence, unknowns, and evidence

High for [installed prompt assembly](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), medium for output quality. No personal history was analyzed or guide shared.
