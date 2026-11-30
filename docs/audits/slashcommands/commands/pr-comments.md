# `/pr-comments`, removed command

Claude commands: /pr-comments
Parity: Removed historical command

## Claude behavior, version, and gates

The [current catalog](https://code.claude.com/docs/en/commands#all-commands) explicitly says this was removed in 2.1.91. Earlier versions fetched GitHub PR comments, inferred the current branch's PR or accepted a URL/number, and required `gh`. In installed 2.1.332 the supported recommendation is to ask Claude directly.

## Jcode equivalent and handler

No core command in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). An agent can use [`bash`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/bash.rs:854) to read comments with an authorized CLI, subject to its normal execution gates. That is capability overlap, not a slash handler.

## Parity classification

Historical command, no current parity target.

## Import recommendation

Do not recreate a removed command for name-count parity. A compatibility hint can direct users to a read-only PR-comment workflow.

## Acceptance scenarios

Recognize the historical spelling without pretending it is current Claude behavior. A replacement must read review threads as well as issue comments and must never post a response merely while retrieving comments.

## Confidence, unknowns, and evidence

High for documented removal. No GitHub requests were made.
