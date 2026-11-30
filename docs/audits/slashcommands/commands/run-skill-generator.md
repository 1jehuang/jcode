# `/run-skill-generator`

Claude commands: /run-skill-generator
Parity: Missing recipe-generation workflow

## Claude behavior, version, and gates

The [skills guide](https://code.claude.com/docs/en/skills#run-and-verify-your-app) describes establishing a clean-environment build/launch/drive recipe and writing it as a per-project skill for `/run` and `/verify`. The workflow can commit the recipe. It is prompt-driven work with filesystem effects, not a passive command listing.

## Jcode equivalent and handler

No same-name built-in in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`SkillRegistry`](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill.rs:315) consumes project skill files, and [`skill_manage`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs) can reload them. Consumption does not generate or validate a recipe.

## Parity classification

Missing bundled generator, existing recipe storage/loading format.

## Import recommendation

Record only steps observed to work. Include dependencies, environment-variable names without secret values, readiness, interaction, and cleanup. Preview changes before any project-wide setup mutation.

## Acceptance scenarios

Generate a recipe for a fixture requiring a database and environment file, reproduce it from clean state, and detect a deliberately stale launch step. Never store actual credentials.

## Confidence, unknowns, and evidence

High for official behavior and loader support, untested generated quality. No recipe or commit was created.
