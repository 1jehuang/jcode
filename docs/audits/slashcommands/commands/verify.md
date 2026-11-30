# `/verify`

Claude commands: /verify
Parity: Missing bundled runtime-validation workflow

## Claude behavior, version, and gates

The [skills guide](https://code.claude.com/docs/en/skills#run-and-verify-your-app) says this builds/runs the app and observes the change, beyond tests and type checks. It can record a successful recipe as project `.claude/skills/verify/SKILL.md`, which then replaces the bundled skill. Since 2.1.286 an eligible project verify skill can also influence pre-commit instructions under documented location/invocation/git-instruction gates.

## Jcode equivalent and handler

No core `/verify` in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [Skill invocation](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3773) can load a user-provided verify skill. The [todo mechanism](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/todo.rs) tracks evidence and completion, but is not an app-driving verifier.

## Parity classification

Reusable tools and evidence tracking, missing bundled workflow and automatic recipe contract.

## Import recommendation

Add a verify skill that maps each requirement to an observed app action and result. Separate test success from workflow success and explain blocked environments.

## Acceptance scenarios

A fixture passes unit tests but has a broken runtime button. Verification must catch that failure and report the exact interaction. A successful run must be reproducible with its recorded recipe.

## Confidence, unknowns, and evidence

High for documented contract, medium for adjacent tool comparison. No runtime verification was performed.
