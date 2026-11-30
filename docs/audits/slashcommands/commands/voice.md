# `/voice`

Claude commands: /voice
Parity: Partial voice capability

## Claude behavior, version, and gates

The [voice guide](https://code.claude.com/docs/en/voice-dictation) documents persistent enablement, `hold|tap|off`, and live text in the composer. Requires a claude.ai sign-in, working microphone, and platform recording support. Direct API keys and Bedrock/Agent Platform/Foundry are excluded. WSL requires WSLg. VS Code Remote sessions do not support its microphone path. A macOS enablement check can trigger the OS microphone prompt.

## Jcode equivalent and handler

[`handle_dictation_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands.rs:2626) starts/stops recording with bare `/voice`, supports voice history, and rejects other arguments. The [help](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input_help.rs:135) documents Nari credentials, recorder discovery, Ctrl+Space, and final transcription sent as `<transcription>` while typed composer text stays in place. This differs from Claude's live composer mixing and persistent mode selection.

## Parity classification

Partial voice capability, different service, interaction, and submission semantics.

## Import recommendation

Add explicit hold/tap/off semantics and a preview-before-send option. Explain recorder and service availability independently of the model provider.

## Acceptance scenarios

Use synthetic audio in isolation to test cancellation, typed text preservation, long transcripts, recorder failure, and no accidental submission on mode changes.

## Confidence, unknowns, and evidence

High for handlers and documented gates. No microphone, recorder, or external speech service was used.
