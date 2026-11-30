# `/chrome`

Claude commands: /chrome
Parity: Alternative browser capability

## Claude behavior, version, and gates

The [Chrome guide](https://code.claude.com/docs/en/chrome#prerequisites) documents status, permissions, reconnect, and connected-browser selection. Requires Claude in Chrome extension 1.0.36 or later, a supported Chromium browser, and `/login` using a claude.ai account. API keys and long-lived setup tokens do not enable it. WSL, third-party providers, and organizations with Claude Code ZDR are excluded. Choosing a browser is meaningful when several extensions connect.

## Jcode equivalent and handler

No `/chrome` route in the [registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs). [`browser.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/browser.rs), [`browser_fast.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/browser_fast.rs), and [`browser_safari.rs`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/browser_safari.rs) implement browser tooling through different integrations. Tool capability is broader than this missing setup/status command and does not imply Claude-extension authentication compatibility.

## Parity classification

Missing setup command, existing alternative browser automation.

## Import recommendation

Create a provider-neutral browser connection inspector that reports selected browser, profile, permissions, transport, and available actions.

## Acceptance scenarios

With fixture connection metadata, distinguish no browser, extension missing, wrong account, multiple browsers, and disconnected transport. A status query must not navigate or launch a browser.

## Confidence, unknowns, and evidence

High for official gates and route absence, medium for capability comparison. No browser actions were performed.
