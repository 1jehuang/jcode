# `/setup-bedrock`

Claude commands: /setup-bedrock
Parity: Missing provider-specific wizard

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) and [Bedrock guide](https://code.claude.com/docs/en/amazon-bedrock) describe interactive authentication, region, and model-pin configuration. Hidden until `CLAUDE_CODE_USE_BEDROCK=1`, but typable in full. First-time setup is also reachable from login. Installed byte 319524515 confirms a separate enablement condition and hidden-state check, so hidden does not mean disabled.

## Jcode equivalent and handler

No same-name built-in in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [Provider setup](/Users/siavash/Projects/jcode/src/cli/commands/provider_setup.rs) and [authentication command handling](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/auth_account_commands.rs) are adjacent onboarding paths. They do not prove Bedrock auth/region/model-pin parity.

## Parity classification

Missing provider-specific setup command.

## Import recommendation

Add a wizard only for a supported backend. Keep credentials in user storage and show region/model validation independently from authentication.

## Acceptance scenarios

Use mock credentials and region responses, validate selected models, preserve unrelated profiles, and ensure cancellation writes nothing. Error messages must distinguish IAM, region, and model access failures.

## Confidence, unknowns, and evidence

High for [installed registration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json), medium for backend equivalence. No cloud configuration changed.
