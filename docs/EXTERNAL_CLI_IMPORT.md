# External CLI imports

Jcode does not copy skills or MCP configuration from other CLI tools on first
run unless you explicitly opt in. This keeps headless runs from unexpectedly
copying large skill trees or duplicating secret-bearing environment values into
`~/.jcode`.

## Skills

To copy skills from `~/.claude/skills` and `~/.codex/skills` into
`~/.jcode/skills` on first run, set:

```bash
JCODE_IMPORT_EXTERNAL_SKILLS=1
```

The import only runs while `~/.jcode/skills` does not exist.

## Codex MCP servers

To import MCP servers from `~/.codex/config.toml` into `~/.jcode/mcp.json` on
first run, set:

```bash
JCODE_IMPORT_CODEX_MCP=1
```

Configured `env` values from Codex are omitted by default so potential secrets
are not copied into jcode's plaintext config. If you explicitly want to copy
those values too, also set:

```bash
JCODE_IMPORT_CODEX_MCP_ENV=1
```

Remove `~/.jcode/mcp.json` before retrying if you change the opt-in flags.
Claude Code MCP configuration remains a live read-only source and is never
copied into `~/.jcode/mcp.json`.
