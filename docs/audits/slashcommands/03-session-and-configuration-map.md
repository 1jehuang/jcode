# Session and configuration command map

This comparison was researched on 2026-11-30 against the current official Claude Code command reference and public changelog, whose latest entry is 2.1.332. The supplied installed artifact is `/Users/siavash/.local/share/claude/versions/2.1.332`. Documentation describes the supported contract. Artifact evidence, when linked in individual reports, establishes packaged code or registration only. No account, user setting, live session, clipboard, or terminal configuration was changed for this audit. Jcode conclusions below come from following Rust dispatch into handlers and state changes, not from running a synthetic prompt against the shared daemon. Runtime acceptance scenarios are proposed checks, not reported passes.

The command files in [commands](/Users/siavash/Projects/jcode/docs/audits/slashcommands/commands/) contain the import recommendations and acceptance scenarios. Each classification describes the behavior examined, not complete end-to-end equivalence. `Missing` means absent from the examined built-in registry and dispatch, not impossible to recreate with a skill or an agent request. User-authored skills can occupy names absent from that registry.

| Claude command family | Jcode mapping | Classification and useful import |
| --- | --- | --- |
| `/clear`, `/new`, `/reset` | `/clear` creates a new session. `/reset` reviews banked usage resets | Partial, with a `/reset` collision. Add `/new` and named clear, never silently replace `/reset` |
| `/compact [instructions]` | `/compact`, `/compact mode ...` | Partial. Add summary focus instructions without consuming mode arguments |
| `/autocompact` | Config and compaction manager modes | Missing command. Expose validated threshold and explicit setting scope |
| `/context [all]` | `/context` diagnostic snapshot | Partial. Add measured context categories and a concise view |
| `/resume`, `/continue` | `/resume`, `/sessions`, `/session` picker. Connected `/continue` resumes interrupted live sessions | Partial, collision. Add ID/name lookup without replacing continue-all |
| `/branch` | Session cloning under `/fork` | Missing command. Clone and switch in the same terminal |
| `/fork [prompt]` | `/fork`, `/split` clone and open terminal | Partial. Distinguish terminal clone from unattended background copy |
| `/rename [name]` | `/rename <name>`, `/rename --clear` | Partial. Add generated titles and sanitize display controls |
| `/history` | Prompt-history keyboard navigation | Concept only. Current official catalog does not establish this slash command |
| `/rewind`, `/checkpoint`, `/undo` | `/rewind`, `/rewind N`, `/rewind undo` | Partial. Add selected-range summarization and deliberate alias handling |
| `/export`, `/copy` | `/transcript` opens persisted session file | Missing export/copy contracts. Render text rather than expose storage JSON |
| `/model` | Model picker and provider model switching | Partial. Jcode saves session routing, Claude normally also saves default |
| `/effort` | Provider-specific reasoning controls | Partial. Preserve capability negotiation and define `auto` and `status` |
| `/fast` | Service-tier controls, including OpenAI priority default | Collision. Provider, billing, persistence, and bare-command semantics differ |
| `/config`, `/settings` | `/config` prints config, init/create/edit subcommands | Partial. Add validated preference editing and explicit persistence |
| `/status` | `/auth`, `/version`, `/context` | Different-name composition, no single status tab |
| `/statusline` | Built-in status and info widgets | Missing configurator. Prefer safe declarative widgets over arbitrary shell commands |
| `/theme` | Automatic theme detection and `/colors` | Missing picker. `/theme` in an SSH rejection list is not a local implementation |
| `/color` | `/color` aliases `/colors`, persisted palette roles | Collision. Claude changes session prompt-bar color |
| `/terminal-setup` | Terminal diagnosis and setup | Platform-specific partial. Compare terminal-specific effects |
| `/vim` | No built-in toggle identified | Removed by Claude since 2.1.92. Do not treat it as a current import gap |
| `/keybindings` | `/keys` diagnostics alias | Collision. Claude opens its keybindings file |
| `/focus`, `/tui`, `/scroll-speed` | Existing TUI layout/rendering mechanisms | Missing user contracts, renderer-specific requirements |
| `/output-style`, `/recap` | No direct built-in handlers | Missing. Keep prompt-affecting styles separate from transient UI summaries |
| `/login`, `/logout` | Multi-provider interactive authentication | Partial. Provider selection and account targeting differ |
| `/usage`, `/cost`, `/stats` | `/usage` provider report, `/stats` productivity report | Partial and alias collision. Keep usage limits distinct from transcript analytics |
| `/rate-limit-options` | Recovery watcher and usage reset flows | Missing menu. Reuse provider-specific recovery, require review before spending a reset |
| `/usage-credits`, `/extra-usage`, `/upgrade`, `/passes` | `/subscription`, `/subscribe`, `/hosted` | Provider-specific, mostly missing commercial flows |
| `/help` | `/help`, `/?`, `/commands`, topic help | Partial. Validate actual routability and mode availability |
| `/feedback`, `/bug`, `/share` | `/feedback <text>` telemetry | Partial feedback, missing consent/report-bundle workflows |
| `/doctor`, `/checkup` | `/auth doctor`, keymap diagnosis, `/fix` | Partial. Current Claude doctor is a bundled skill, not only an installation executable |
| `/heapdump` | Rust runtime, debug diagnostics | Platform-specific. Import a redacted diagnostic report, not a JavaScript heap command |
| `/release-notes` | `/changelog` | Different-name, partial version navigation |
| `/restart`, `/update` | `/restart`, `/reload`, `/update` | Collision. Jcode restart explicitly uses the same binary |
| `/exit`, `/quit` | `/quit` | Different-name/partial. Auth-cancel handling accepts `/exit`, normal dispatch needs separate validation |
| `/powerup`, `/stickers`, `/radio` | No direct built-in handlers | Missing optional discovery and promotion commands |

## Evidence and boundaries

The official [commands reference](https://code.claude.com/docs/en/commands#all-commands) now supersedes the older slash-command table in [interactive mode](https://code.claude.com/docs/en/interactive-mode#commands). The public [2.1.332 changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332) records fixes to context rendering, usage performance, compaction failure recovery, feedback defaults, model aliases, and resumed-session history. Reading those entries does not establish that every account can access every command. Catalog rows include removed commands such as `/vim`, so the catalog's coverage count is not a live-command count.

Installed evidence uses artifact SHA-256 `5b8214f8f082f3187420b27b4063b9b4f4d9412cd66ea436d6d1966ad582700f`. The [retained command objects](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) and [focused excerpts](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/focused-excerpts.json) distinguish real registrations from generated stubs, policy gates, visibility, and noninteractive requirements. In particular, `/vim` retains a hidden moved-to-config stub, `/output-style` has both a moved stub and gated legacy implementation, `/name` is a shipped rename alias absent from its public row, and `/statusline` refuses setup in safe mode. None of these predicates was executed by this lane.

Jcode's [built-in registry](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs) and [shared local dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs) are separate from its [connected remote input dispatcher](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/input_dispatch.rs). SSH rejects some laptop-local operations explicitly. Individual reports cite absolute local source links with line numbers. These links describe the audit checkout and must be revisited if code moves.

## Recommended implementation order

Fix portability hazards first. Teach help and migration diagnostics that `/reset`, `/continue`, `/color`, `/keybindings`, `/fast`, `/stats`, and `/restart` have different contracts. A generic command-alias importer would produce surprising behavior here.

Then add narrow, testable conveniences: `/new`, `/resume` with ID/name lookup, `/export` with create-new file semantics, `/copy N` with a file fallback, `/effort status`, and `/release-notes`. Keep alias parsing at token boundaries and exercise local, connected remote, disconnected, and SSH paths independently.

Context work needs deeper changes. Focused compaction and selected-range summaries must preserve retained messages, tool-call/result pairing, session recovery, and provider conversation state. Context charts must distinguish estimates from provider-observed counts. These requirements cannot be satisfied by renaming an existing diagnostic command.

Commercial and account controls must remain provider-specific. Show provider, target account, setting scope, and billing effect before an action that spends a banked reset or changes paid service. Do not copy Anthropic eligibility checks into unrelated provider flows.
