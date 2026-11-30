# `/install-github-app`

Claude commands: /install-github-app
Parity: Missing integration

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes a repository-selection wizard for the Claude GitHub App with optional Actions workflows and secrets. Only github.com repositories are supported. gitlab.com and bitbucket.org remotes produce a notice and exit. The [Actions guide](https://code.claude.com/docs/en/github-actions) supplies setup context. Installed registration at byte 319521576 permits `claude-ai` and `console`, unless `DISABLE_INSTALL_GITHUB_APP_COMMAND` is set. The 2.1.332 changelog fixes re-ticking a workflow after Esc.

## Jcode equivalent and handler

No route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) or [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs). Ordinary shell/GitHub skills are not a hosted app installer.

## Parity classification

Missing product integration, not a reusable alias.

## Import recommendation

Only add a wizard alongside a supported Jcode GitHub App and Actions runner contract. Preview workflow and secret names before writes and detect remote host first.

## Acceptance scenarios

Reject non-GitHub remotes without side effects, preserve existing workflow files, support cancellation at every step, and ensure retries do not duplicate secrets or workflows.

## Confidence, unknowns, and evidence

High for docs and installed declaration in [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). Static registration does not prove successful installation. No app or secrets were changed.
