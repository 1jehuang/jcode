# `/auto-mode-setup`

Claude commands: /auto-mode-setup
Parity: Missing workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) says this drafts `autoMode.environment`, lets the user review it, and saves approved user settings. Pro/Max/Ultra/Team require 2.1.228, or 2.1.233 on native Windows. Enterprise and Console API-key support require 2.1.283. Installed local registration at 319468671 also exposes propose/apply-file forms with an expected SHA-256, while a separate UI form requires workspace and Ink. These static forms must not be presented as a tested public automation API.

## Jcode equivalent and handler

No route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`safety.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/safety.rs) and [`command-risk`](/Users/siavash/Projects/jcode/crates/jcode-command-risk/src/lib.rs) are adjacent policy mechanisms, not Claude's environment-aware classifier setup.

## Parity classification

Missing classifier-configuration workflow.

## Import recommendation

First define a Jcode classifier configuration schema and reviewable proposal format. Never translate environment prose into permission grants without showing the resulting policy.

## Acceptance scenarios

Draft from fixture history, reject stale apply hashes, preserve existing settings, and verify approved environment guidance affects only the intended classifier scope.

## Confidence, unknowns, and evidence

Medium. Official gates and [installed declarations](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) are established, but classifier decisions were not exercised.
