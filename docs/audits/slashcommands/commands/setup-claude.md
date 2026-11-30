# /setup-claude

Claude commands: /setup-claude, /setup-cowork
Parity: Setup building blocks, host-specific guided workflow gap

## Claude semantics and gates

Installed [factory evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/bundled-skills.json) resolves NUl to setup-claude at byte 314246359. Factory byte 354309765 includes alias setup-cowork, userInvocable:true, gate `jh() || Pg()`, and menu description guided setup: choose a role, install a plugin, try a skill and connect tools. It lazily loads SETUP_COWORK_PROMPT and appends optional user guidance.

The [wrapper/alias lookup evidence](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) corroborates factory and alias semantics. The current public command table does not list either name. Static registration does not prove module reachability, current-host eligibility, a successful install or OAuth completion. Full setup prompt was not reconstructed.

## Jcode building blocks and bounded absence

[Plugin manager](/Users/siavash/Projects/jcode/crates/jcode-base/src/plugin.rs:137) resolves user/project installation roots. [Skill loader](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/skill.rs:131) loads installed guidance and gives actionable errors for endorsed but missing skills. [Command dispatch](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:88) routes terminal setup separately. Exact setup-claude/setup-cowork searches over TUI app, base skill/plugin and app-core tools found no dedicated built-in counterpart. Terminal setup is narrower than role/plugin/connector onboarding.

## Import recommendation and acceptance scenarios

Provide Jcode-specific optional onboarding that presents concrete plugin/connector choices and checks actual state. Keep account authentication separate from local installation.

- Selecting a role produces a reviewable plugin/tool proposal.
- Cancelling setup leaves settings and installations untouched.
- Installed skill can be exercised with a harmless example.
- OAuth cancellation never reports a connector as authenticated.

## Unknowns

Host helper identities, full setup script, installation mutation rules and actual OAuth flows remain unverified. No user settings or plugin state was changed in this audit.
