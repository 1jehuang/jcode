# `/remote-control`, `/rc`

Claude commands: /remote-control /rc
Parity: Partial remote access

## Claude behavior, version, and gates

The [Remote Control guide](https://code.claude.com/docs/en/remote-control#requirements) describes remote access to a process that continues running locally. Requires Pro, Max, Ultra, Team, or Enterprise and claude.ai login. Team/Enterprise require admin enablement. Custom roles require both cloud-session and remote-control permissions. API keys, third-party provider endpoints, a non-`api.anthropic.com` base URL, and Claude apps gateways are unsupported. `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` or `CLAUDE_CODE_DISABLE_FEATURE_FLAGS` disables it. Telemetry-only opt-outs work since 2.1.283 unless Trusted Devices requires evaluation. First connection requires one-time consent. Terminal status includes URL/QR and disconnect without stopping local execution.

## Jcode equivalent and handler

[`handle_remote_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_remote.rs:25) implements `/remote status|on|off|pair|revoke`. Bare `/remote` opens the account page for managed-cloud early access. Self-hosted gateway enablement requires a server restart before pairing. [`commands_dispatch.rs`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:132) blocks laptop-local remote management in SSH mode. These are real local control operations, not a model prompt.

## Parity classification

Partial product overlap with different command names, pairing, and hosting model. Jcode's account-page action is not proof that managed remote hosting is generally available.

## Import recommendation

Add a session-specific remote status panel with explicit local-host identity, consent, revocation, and reconnect state. Consider aliases only after defining whether they attach a session or configure a gateway.

## Acceptance scenarios

Pair and revoke an isolated test device, preserve local work after disconnect, reject cross-session attachment, recover from sleep/network loss, and keep local vs remote-host settings unambiguous.

## Confidence, unknowns, and evidence

High for official gates and source control flow. No remote access was enabled, browser opened, or pairing code generated.
