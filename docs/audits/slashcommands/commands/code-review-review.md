# `/code-review`, `/review`, `/ship:review`

Claude commands: /code-review /review
Parity: Partial review workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) and [local-review guide](https://code.claude.com/docs/en/code-review-local) describe a bundled prompt skill for correctness review. It accepts effort `low|medium|high|xhigh|max|ultra`, `--fix`, `--comment`, `--max-findings`, and PR/branch/path targets. GitLab posting requires 2.1.257. Cloud `ultra --post` on github.com requires 2.1.227 and preselects posting in a launch dialog. `/review` is an alias. The separate [`/ship:review` comparison](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/ship-review.md) records the other alias.

## Jcode equivalent and handler

[`handle_review_command_local`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:973) accepts bare `/review` and launches a separate review session. [`build_review_startup_message`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:560) and [`prepare_review_spawned_session`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_review.rs:717) establish its prompt and parent relationship. It does not parse Claude's target and posting flags. The preferred one-shot model is separately selected.

## Parity classification

Partial review intent, different execution and argument contracts.

## Import recommendation

Add explicit target/effort parsing and structured findings before fix/post options. Keep posting opt-in and show the selected repository and PR.

## Acceptance scenarios

Review a fixture diff, branch, PR, and path. Confirm findings cite changed lines, no edits happen without `--fix`, and no comment posts without the requested posting action. Invalid flags must fail before spawning.

## Confidence, unknowns, and evidence

High for local parser and documented skill. Cloud review and third-party posting were not run.
