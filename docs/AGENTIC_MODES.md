# Declarative Agentic Modes (`[modes.<name>]`)

`jcode` ships with built-in starter modes (`coding`, `research`, and `daily`) and lets you customize or add modes under `[modes.<name>]` in `config.toml`.

## Usage

```sh
# Built-in presets
jcode --mode coding
jcode --mode research
jcode --mode daily

# Explicit CLI flags always override mode defaults
jcode --mode research --model gpt-6.2-sol --mcp-tools on-demand
```

Harness API clients can also pass `"mode"` on `create_session`:

```json
{"v":1,"id":2,"req":"create_session","mode":"research"}
```

## Configuration (`config.toml`)

User-defined `[modes.<name>]` entries merge cleanly onto built-in presets of the same name (or create brand-new custom modes):

```toml
default_mode = "coding"

[modes.research]
description = "Scientific research, literature synthesis & data analysis"
mcp_tools = "on-demand"
model = "gpt-6.2-astra"
reasoning_effort = "medium"
require_approval_tools = ["send_email", "git_push"]
max_tokens = 250000
system_prompt_append = """
Prioritize verifiable measurements, exact file/data provenance, and
reproducible commands. Never fabricate citations or metrics; state
assumptions and uncertainty explicitly.
"""

[modes.daily]
description = "Daily operations, email triage, scheduling & decision briefs"
tool_allowlist = ["read", "agentgrep", "webfetch", "websearch"]
mcp_tools = "on-demand"
require_approval_tools = ["send_email", "calendar_write", "bash"]
```

## Tool Ceiling & Safety Rules

- `read_only = true` intersects with `tool_allowlist` using the same ceiling rules as `docs/HARNESS_TOOL_POLICY.md` (`read`, `agentgrep`).
- `require_approval_tools` lists canonical tool names that require explicit user confirmation before executing external side effects.
- Leaving `default_mode` and `[modes.*]` unset preserves 100% of existing `jcode` behavior.
