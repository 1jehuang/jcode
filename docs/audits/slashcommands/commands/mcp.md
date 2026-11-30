# `/mcp`

Claude commands: /mcp
Parity: Substantial connected-client overlap

## Claude behavior, version, and gates

The [catalog](https://code.claude.com/docs/en/commands#all-commands) documents an interactive connection/OAuth list and direct `reconnect`, `enable`, and `disable` operations targeting one server or `all`. In `-p`, bare `/mcp` prints status. `reconnect all` retries failed or authentication-needing servers. The [MCP guide](https://code.claude.com/docs/en/mcp) also documents prompts exposed as commands. Version 2.1.332 adds server-provided skills, a separate extension mechanism. Installed declarations at bytes 319522039 and 319522313 distinguish headless local and immediate UI forms.

## Jcode equivalent and handler

| Client path | Inspected behavior |
| --- | --- |
| Connected TUI | [`handle_runtime_state_commands`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/remote/key_handling.rs:510) opens the loading dialog for bare `/mcp` and forwards arguments through `send_mcp_command` |
| Server runtime | [`RuntimeCommand::Mcp`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:161) calls [`mcp`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/server/runtime_commands.rs:549), implementing status, reconnect, enable/disable, authenticate/clear-auth, and project-server approve/approve-all/reject |
| Local fallback | [`handle_skills_or_mcp_info_command`](/Users/siavash/Projects/jcode/crates/jcode-tui/src/tui/app/state_ui_info_helpers.rs:14) recognizes bare `/mcp` and reports server/tool counts. It does not implement the connected argument grammar |
| ACP | [`parse_acp_slash_command`](/Users/siavash/Projects/jcode/src/cli/acp.rs:2011) supports model/models/effort, not this slash contract |

The [`McpManagementTool`](/Users/siavash/Projects/jcode/crates/jcode-app-core/src/tool/mcp.rs:607) is another API. The server runtime persists enablement overrides and project approvals, updates live status, and handles OAuth only for HTTP/SSE. This is actual management logic, not merely a report string.

## Parity classification

Substantial connected-client overlap, limited local fallback, unsupported ACP spelling. Claude-style `all` fanout and MCP prompt/skill command contributions still need comparison. Do not call argument management globally absent.

## Import recommendation

Unify local and connected operations where practical, document client limits, and add supported `all` fanout only after checking existing failure semantics. Track tools, prompts, and skills as different contributions with collision rules.

## Acceptance scenarios

Reconnect a failed fixture server without restarting healthy ones, disable all, re-enable one, and verify publication to an already-running session. Check project approval persistence and headless text status. OAuth-required status must be inspectable without launching a browser. Test each client independently.

## Confidence, unknowns, and evidence

High for inspected connected and fallback routing. [Installed declarations](/Users/siavash/Projects/jcode/docs/audits/slashcommands/claude-artifact-evidence/command-objects.json) establish registration, not successful authentication. No server state or credentials were changed.
