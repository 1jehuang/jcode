# `/init`

Claude commands: /init
Parity: Missing workflow

## Claude behavior, version, and gates

The [command reference](https://code.claude.com/docs/en/commands#all-commands) says this initializes `CLAUDE.md`. `CLAUDE_CODE_NEW_INIT=1` enables an interactive flow covering skills, hooks, and personal memory. Discovery of Codex or Gemini configuration offers `/import`. This workflow may write project files, so help strings alone cannot establish its resulting content.

## Jcode equivalent and handler

No built-in `/init` handler was found in the [command registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) and [local dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). Jcode consumes project instructions through [`prompt.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/prompt.rs:1082), but consuming an existing `AGENTS.md` is not an initializer. A user-installed skill named `init` is a dynamic extension, not core parity.

## Parity classification

Missing built-in onboarding workflow, existing instruction-file consumption.

## Import recommendation

Provide a reviewable starter `AGENTS.md` workflow. Detect existing instructions and offer a diff rather than overwriting them. Keep configuration import separate from content generation.

## Acceptance scenarios

Initialize an empty fixture repository, then repeat with existing `AGENTS.md`, `CLAUDE.md`, and nested rules. Preserve user content, avoid credentials in generated guidance, and show exactly which files will change.

## Confidence, unknowns, and evidence

High for bounded built-in absence and official description. No initializer or model-generated writing was executed.
