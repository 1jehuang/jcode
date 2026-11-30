# `/plugin-authoring`

Claude commands: /plugin-authoring
Parity: Missing mod authoring workflow

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) describes a built-in-plugin skill containing mod-authoring reference material, available since 2.1.287. Claude can load it automatically. Disabling its built-in plugin removes it. [Mods](https://code.claude.com/docs/en/plugins/mods/overview) run code in the Claude process, a different contract from prompt-only plugin commands.

## Jcode equivalent and handler

No core command in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`plugin_commands.rs`](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill/plugin_commands.rs:1) loads manifest command text and explicitly keeps model/tool declarations as metadata. This is not an implementation of the Claude mod API.

## Parity classification

Missing authoring reference and incompatible mod runtime.

## Import recommendation

Provide Jcode-specific authoring guidance and component validators. Do not import Claude mod code as though it were portable Markdown.

## Acceptance scenarios

Validate a prompt-command plugin successfully and diagnose a mod entry point as unsupported. Generated examples must execute against Jcode's actual APIs.

## Confidence, unknowns, and evidence

High for documented classification and Jcode source boundary. No mod was loaded.
