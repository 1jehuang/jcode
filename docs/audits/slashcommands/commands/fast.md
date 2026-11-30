# `/fast`

Claude commands: /fast
Parity: collision

Claude's `/fast [on|off]` controls a faster, higher-priced configuration of supported Anthropic models. Bare invocation opens a confirmation/toggle UI. Current documentation includes supported Fable/Opus models, subscription usage-credit billing, organization enablement, special cloud-provider behavior, and restricted `-p` availability. The running turn normally finishes at its original speed. On 2026-11-30 the docs warn that Opus 4.8 fast mode is being removed, so that model is not a safe evergreen acceptance fixture.

Jcode's [fast handler](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/model_context_commands.rs:160) uses service tiers. Bare `/fast` and `/fast status` report state rather than toggle it. `/fast on|off` delegates service-tier changes, while `/fast default ...` reads or writes the saved OpenAI priority preference. These provider controls differ from Claude's supported model set, billing, automatic model switching, and preference rules.

Parity is a **collision**, with partially shared intent. Keep provider-specific tier semantics and make the provider, price implication, current tier, and saved-default scope visible. Add a capability-aware chooser rather than copying an Anthropic-only toggle contract across all backends.

Acceptance should cover a supported provider tier, an unsupported provider, bare status, explicit on/off, saved default, failed persistence, model switching, and a mid-turn update. Capture the actual request tier in task-owned isolation. No paid-mode setting or account preference was changed during this audit.

Confidence is high for the parser and official gates. The artifact lane recovered 2.1.332 local-JSX and local control-request registrations with gates `!Aa()` and `ge()`. Their presence does not establish the predicates' account outcomes. Sources: [fast mode](https://code.claude.com/docs/en/fast-mode#requirements), [commands](https://code.claude.com/docs/en/commands#all-commands), [artifact inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md), [public changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).
