# `/plugin`, `/plugins`, `/marketplace`

Claude commands: /plugin /plugins /marketplace
Parity: Partial component compatibility

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) documents `/plugin [subcommand]` with a menu and direct list/install/enable/disable operations. Installation may activate a plugin immediately or require reload. The [plugin CLI reference](https://code.claude.com/docs/en/plugins/cli-reference) is the second behavioral source. The catalog omits plural aliases, but the installed 2.1.332 declaration at byte 320224894 explicitly registers `plugins` and `marketplace`. This is a concrete example of documentation being incomplete.

## Jcode equivalent and handler

[`plugin_command.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/plugin_command.rs:9) parses discover, installed, errors, list, install, enable, disable, uninstall, update, marketplace operations, and user/project/local scope. [`handle_info_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1696) opens the plugin dialog and blocks laptop-local management in SSH mode. The parser's tests explicitly reject `/plugins`. [`plugin_commands.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill/plugin_commands.rs:1) loads manifest commands as inert prompt definitions. Model metadata is not executed as a model switch.

## Parity classification

Strong management overlap, partial component compatibility. Marketplace management does not imply support for Claude mods or every plugin component.

## Import recommendation

Show per-component support before installation, including unsupported model metadata, mods, hook types, and MCP refresh requirements. Add the installed plural and marketplace aliases if command compatibility is desired. Their registration is established, although each management operation still needs behavioral validation.

## Acceptance scenarios

Install a fixture at each scope, enable and disable it, reload, and confirm command, hook, and MCP removal. A plugin with unsupported declarations must show errors rather than silently promise equivalent execution.

## Confidence, unknowns, and evidence

High for parser and local routing. No marketplace was contacted or plugin installed. Claude alias registration is confirmed by [command-objects.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), not by free-string occurrence.
