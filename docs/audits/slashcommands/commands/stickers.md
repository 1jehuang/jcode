# `/stickers`

Claude commands: /stickers
Parity: missing

Claude's documented command checks sticker availability. The reference does not establish purchase, shipment, account eligibility, or destination behavior. Those details should not be invented from the name.

The installed [command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json), original offset 320230092, record a local command gated by `$mo("stickers")`, noninteractive false, loading `chunk-y6sbn3f9.js`. This establishes a gate and loader, not inventory availability. The gate was not executed.

No sticker-availability handler was found in Jcode's examined [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:1) and [dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229). This is a promotional service gap, not a coding capability gap.

Parity is **missing**. Import only if Jcode has an actual supported merchandise service. Otherwise give a short unsupported-command hint rather than routing an arbitrary request to the model as if it had inventory access.

Acceptance for a future implementation should cover available/unavailable/network-failure states and prove that a lookup cannot place an order or expose addresses. No inventory or shipping service was contacted here.

Confidence is high for the limited documented purpose and bounded absence, low for private eligibility logic. Sources: [commands](https://code.claude.com/docs/en/commands#all-commands), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).
