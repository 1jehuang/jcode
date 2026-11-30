# `/setup-vertex`

Claude commands: /setup-vertex
Parity: Missing provider-specific wizard

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) and [Agent Platform guide](https://code.claude.com/docs/en/google-vertex-ai) describe authentication, project, region, and model pins. The command is hidden until `CLAUDE_CODE_USE_VERTEX=1`, remains typable in full, and is offered on first-time login. Installed byte 319524730 separates an enablement helper from the visibility environment variable.

## Jcode equivalent and handler

No same-name route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [Provider setup](/Users/siavash/Projects/jcode/src/cli/commands/provider_setup.rs) is adjacent. A Google/Gemini login flow is not sufficient evidence of Claude-on-Agent-Platform project/region/model routing.

## Parity classification

Missing provider-specific setup contract.

## Import recommendation

Validate the supported cloud backend before exposing a compatibility wizard. Show selected project and region, credential source, model mapping, and any unsupported fields.

## Acceptance scenarios

Mock expired application-default credentials, a wrong project, an unavailable region, and a valid model. Save only validated user-scoped configuration and preserve existing profiles.

## Confidence, unknowns, and evidence

High for [registration](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json), medium for Jcode backend comparison. No authentication or cloud request ran.
