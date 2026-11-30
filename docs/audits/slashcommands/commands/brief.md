# `/brief`

Claude commands: /brief
Parity: Missing output-routing mode

## Claude behavior, version, and gates

Installed 2.1.332 byte 336362759 declares an immediate local UI command gated by `enable_slash_command`. Its inline handler flips `isBriefOnly`, checks account availability before enabling, applies flag settings, and injects a reminder requiring a dedicated output tool because ordinary text is hidden. This is stronger evidence than a matching string: the state transition and emitted instruction are present. It is absent from the public [catalog](https://code.claude.com/docs/en/commands).

## Jcode equivalent and handler

No `/brief` entry in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). Jcode's display settings in [`commands.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs) do not establish an alternate output-tool-only protocol. A request for concise replies is ordinary prompt guidance, not this mode.

## Parity classification

Missing gated output-routing mode. Actual account exposure remains unknown.

## Import recommendation

Do not import the hidden mode as a verbosity alias. A comparable mode needs a renderer/tool contract that guarantees visible output and safe fallback.

## Acceptance scenarios

Enable with an eligible fixture account, reject an ineligible one without changing state, and verify tool output is visible while ordinary text follows the declared policy. Disable and restore normal output.

## Confidence, unknowns, and evidence

High for the inline handler in [registry-members.json](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry-members.json). No account-gated mode or output renderer was exercised.
