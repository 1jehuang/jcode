# `/reload-plugins`

Claude commands: /reload-plugins
Parity: Partial refresh infrastructure

## Claude behavior, version, and gates

The [plugin reference](https://code.claude.com/docs/en/plugins/cli-reference#reload-plugins) documents reloading active components without restart, reporting counts and errors. A change to MCP tools that invalidates prompt cache is skipped with a warning unless `--force` is supplied. Since 2.1.260 it also works in headless, SDK, and Desktop contexts, but only for directly typed input and without plugin MCP changes there. Installed byte 320225184 declares a local, headless-capable command with `--force`.

## Jcode equivalent and handler

No same-name command in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`plugin_mcp_refresh.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/plugin_mcp_refresh.rs) and [`manager/plugin_reload.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/mcp/manager/plugin_reload.rs) provide relevant refresh machinery. [`state_ui_runtime.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_runtime.rs:35) refreshes client skill snapshots. These are separate operations rather than one complete slash transaction.

## Parity classification

Partial refresh infrastructure, missing unified command.

## Import recommendation

Expose a component-by-component reload result and preserve last-good state on failure. Define tool-publication/cache consequences before copying `--force`.

## Acceptance scenarios

Change a fixture skill, hook, and MCP definition during a session. Reload once, verify each consumer updates, then introduce malformed config and retain working components with explicit errors.

## Confidence, unknowns, and evidence

High for inspected infrastructure and [installed declaration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json). No plugin reload ran.
