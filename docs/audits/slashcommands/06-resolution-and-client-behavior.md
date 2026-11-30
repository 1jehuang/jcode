# Command resolution and client behavior

Audit date: 2026-11-30. Jcode source baseline: `005fcbb160`. Claude Code target: installed `2.1.332`, with the public command reference captured separately. This file compares parsing and routing rules that affect many commands. Per-command behavior belongs in the individual files.

## Execution and completion are different contracts

Claude Code's [commands reference](https://code.claude.com/docs/en/commands.md) says a command executes only at the start of a message. Its [interactive-mode reference](https://code.claude.com/docs/en/interactive-mode.md#complete-a-command-mid-prompt) permits completion partway through a prompt, but completion inserts text. It does not make an embedded built-in execute. The command reference also describes chaining up to six skills at the start of a message, passing trailing text to each skill.

Jcode's local TUI intentionally scans the entire input for registered built-ins at whitespace boundaries. [find_known_commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/slash_command_parser.rs:13) accepts names at the start or after whitespace. [dispatch_local_command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:229) selects sequence dispatch when the first match follows prose or when more than one built-in occurs. [dispatch_command_sequence](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:239) moves preceding prose into the first command's arguments and dispatches each matched command in order.

This behavior is backed by existing source tests. [embedded_known_slash_command_after_whitespace_is_dispatched](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tests/slash_command_boundaries.rs:50) submits `prefix /help` to the dispatcher. [multiple_known_slash_commands_dispatch_in_order](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tests/slash_command_boundaries.rs:32) verifies two built-ins in one submission. These tests were inspected during this audit, not executed as a claim of interactive runtime validation.

| Input | Claude documented contract | Jcode local TUI source contract |
| --- | --- | --- |
| `/help` | Execute a command | Dispatch to the built-in help handler |
| `prefix /help` | Ordinary prompt text, even if completion suggested the command | Detect the built-in and pass `prefix` as its arguments |
| `/help compact /test help` | No general built-in chaining contract established | Split into known built-ins and dispatch in order |
| `/skill-a /skill-b do XYZ` | Load up to six skills and pass trailing text to each | The skill resolver returns one skill invocation. General multi-skill stacking is not established by that resolver |
| A quoted or backticked command name | Execution still requires a command at the message start | The scanner skips quotes, inline backticks, escapes and fenced code |
| `/tmp/shot.png` | A path is not a command name | Exact registered-name matching and file-drop guards protect ordinary paths |

The path and quote handling is visible in [scan_slash_tokens](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/slash_command_parser.rs:43) and [boundary tests](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/tests/slash_command_boundaries.rs:85). This is a bounded comparison of those paths, not a claim that every shell, Markdown or Unicode quoting form has been tested.

## Built-ins, skills and duplicate names

Jcode [runs built-in dispatch before skill resolution](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3733). When built-in dispatch does not claim the input, [the skill path](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:3774) resolves the invocation, checks whether the skill is turned off, and activates the skill. Missing skills can trigger a refreshed snapshot before an error. [resolve_invocation](/Users/siavash/Projects/jcode/crates/jcode-base/src/skill/invocation.rs:14) chooses the longest registered skill name, including names with spaces. It returns one name and an optional prompt.

The [completion catalog](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:346) starts with public built-ins and appends installed skills. A shared `seen` set removes duplicate spellings. Hidden built-ins are excluded from suggestions. The source does not encode a full command policy in this registry. The `public` and `remote` constructors currently store the same fields, as shown in the [registry metadata](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:14).

Claude's command menu combines built-ins, bundled skills, user skills, plugins and MCP prompts. The exact installed registry and dispatcher evidence is recorded in [the Claude inventory](/Users/siavash/Projects/jcode/docs/audits/slashcommands/01-claude-code-inventory.md). The [public documentation snapshot](/Users/siavash/Projects/jcode/docs/audits/slashcommands/evidence/claude-public-catalog.json) alone cannot establish the account's enabled menu or duplicate-name precedence.

## ACP is a separate implementation boundary

Jcode's [parse_acp_slash_command](/Users/siavash/Projects/jcode/src/cli/acp.rs:2011) directly recognizes `model`, `models`, and `effort`. It rejects arguments to `/models`. Unknown names return `None` from this parser rather than running the TUI dispatcher.

ACP also [resolves registered skills](/Users/siavash/Projects/jcode/src/cli/acp.rs:1960), including `$name` syntax, and leaves unknown names and path-like text available to the ordinary prompt path. A leading space escapes built-in and skill interpretation. [acp_skill_commands](/Users/siavash/Projects/jcode/src/cli/acp.rs:1984) omits whitespace-bearing skill names and names shadowing the three built-ins from the advertised list. Typed invocation and menu advertisement therefore differ even within ACP.

A feature available in the TUI is not automatically available in T3 Code, an editor, or another ACP host. The host may implement its own commands as well. Testing a host's slash menu cannot prove what the Jcode ACP backend handles.

## Connected sessions and SSH require route-specific evidence

The in-process dispatcher is shared between local TUI submission and some disconnected-client paths. A connected remote session has [its own handler chain](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:235). SSH adds another distinction: [presentation commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:15) belong to the displaying terminal, while [unsupported local commands](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:106) must not act on laptop state for a remote session. The [SSH fallback guard](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/commands_dispatch.rs:273) blocks commands outside the audited presentation set instead of silently executing against local storage.

Import work needs an explicit decision about where state lives. Adding a spelling to `REGISTERED_COMMANDS` neither adds an ACP handler nor makes a stateful command safe for SSH.

## Scheduling while a turn runs

Claude's [command reference](https://code.claude.com/docs/en/commands.md) describes queuing commands until the current turn ends, with immediate exceptions such as `/status`, `/tasks` and `/usage`. Fullscreen adds immediate dialog commands. The exact command, renderer and version matter.

Jcode's [send_action](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:1263) routes leading slash input through submission while processing. [try_queue_command](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:1119) implements explicit Ctrl+Enter queuing, and [run_queued_commands_local](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/input.rs:1197) drains queued commands after a turn until one starts another turn. Individual handlers can still interrupt, reject or defer work. This audit establishes that the entry policies differ. It does not infer a single busy-state behavior for every handler.

## Import recommendation

Introduce a command descriptor shared by help, completion and dispatch adapters. It should describe canonical name, aliases, command kind, argument parser, supported clients, state owner, availability reason, and behavior during a running turn. Keep client-specific presentation behind adapters. Preserve exact-name and path guards.

For Claude-compatible execution, keep embedded completion but require a leading command for execution. Treat multi-skill stacking as its own parser with an explicit limit and deterministic argument forwarding. Do not obtain stacking by splitting on every known built-in. Because Jcode currently tests embedded execution, this change requires a deliberate compatibility decision and updates to those tests.

Before adding aliases, resolve collisions such as `/reset`, `/color`, `/diff`, `/memory`, `/agents` and `/plan` using their individual comparison files. A compatibility alias should not silently replace an existing Jcode operation.

Acceptance scenarios for this work are:

1. `Explain /help` reaches the model unchanged while completing `/hel` in that sentence remains available.
2. A leading built-in, its aliases and invalid arguments behave consistently across supported clients. Unsupported clients return a local capability explanation.
3. Two leading skill invocations receive the intended common trailing text. Too many skills produce a clear error, and built-ins do not accidentally join a skill chain.
4. Paths, quoted names, fenced code and escaped slashes remain ordinary prompt content in all adapters.
5. A plugin skill with a built-in spelling produces deterministic dispatch and an explained menu entry. Loading or removing a plugin invalidates relevant completion caches.
6. During a running turn, informational commands, settings changes and turn-starting workflows follow declared policies without losing a drafted prompt or image attachments.
7. SSH commands operate on the declared host. Disconnection does not turn a remote state change into a laptop-local action.

## Evidence limits

The Jcode findings above are source observations against the baseline commit, with existing tests read as corroboration. The Claude parsing and busy-state findings in this file are public documentation claims, to be read alongside the installed artifact inventory. No agent was asked to transmit feedback, publish artifacts, install applications, change account settings, or execute destructive slash commands to verify their outcomes. Those end-to-end behaviors remain acceptance work for a future implementation.
