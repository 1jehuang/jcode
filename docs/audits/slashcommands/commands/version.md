# `/version`

Claude commands: /version

Parity: partial

Claude ships UI and local `/version` declarations, both explicitly `isEnabled:()=>!1`. They appear in `YEd()`, not the active `dfl()` table. Thus `/version` is a rejected active-member candidate in this artifact. See [object candidates](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) and [registry construction](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/registry.json). This differs from the harmless terminal `--version`, which REA observed returning `2.1.332 (Claude Code)` in [runtime evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/rea-observations.json).

Jcode has an actual `/version` route in [state_ui.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui.rs:1735), and supports presentation-local version handling over SSH in [commands_dispatch.rs](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:76). The identity of client versus server is therefore part of its contract.

Keep the useful Jcode command. Acceptance should identify client and serving-daemon versions separately when they differ, and agree with the matching CLI binary's version. Do not enable a dormant Claude route merely to copy a spelling. Confidence is high for disabled declarations and existing Jcode routing. No binaries were updated.
