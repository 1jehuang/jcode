# `/security-review`

Claude commands: /security-review
Parity: Missing bundled workflow

## Claude behavior, version, and gates

The [reference](https://code.claude.com/docs/en/commands#all-commands) says this reviews branch changes against origin's default branch for injection, authentication, and data-exposure issues. An `origin` remote is required. Missing `origin/HEAD` can cause an ambiguous-argument failure. This is targeted security analysis, not a sandbox or permission editor.

## Jcode equivalent and handler

No core route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`/review`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973) is a general review session. A dynamically installed security-audit skill can supply instructions through [`skill_manage`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs), but its presence is environment-specific.

## Parity classification

Missing bundled security workflow, adjacent general review tooling.

## Import recommendation

Ship a security-review skill with explicit base selection, threat assumptions, confidence filtering, and reproducible findings. Avoid reporting a clean scan when base resolution failed.

## Acceptance scenarios

Use fixture branches with a real injection flaw and a false positive. Test missing origin and origin/HEAD. Require a file/line, exploit preconditions, and a meaningful fix for each retained finding.

## Confidence, unknowns, and evidence

The installed [registry member](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json) identifies `security-review` as a prompt constructor, checks that the working directory is a git repository, loads frontmatter/tool guidance, and expands content before the model runs. This establishes prompt assembly, not a completed security analysis.
