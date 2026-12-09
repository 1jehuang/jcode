# Agentic Modes (`[modes.<name>]`)

`jcode` ships with built-in starter modes (`coding`, `research`, and `daily`) and lets you customize or add modes under `[modes.<name>]` in `config.toml`.

Each mode bundles its own base prompt (dropping coding-only rules for non-coding domains), swarm parallelization topology, tool policy, MCP exposure mode, reasoning effort, and approval-gated tools.

## Quick start

```bash
jcode --mode coding
jcode --mode research
jcode --mode daily
```

Switch or inspect modes mid-conversation inside the TUI without restarting:

```text
/mode
/mode research
/mode daily
/mode coding
```

## Efficiency logging

Every completed non-debug assistant turn appends a compact one-line JSON record to `~/.jcode/efficiency.jsonl` containing timestamp, session ID, active `mode`, provider, model, token/cache counts, latency, and tool fan-out (`tool_calls`, `parallel_tools`) so you can compare efficiency across modes over time.

## Built-in presets

| Mode | Purpose | Tool policy | Parallelization topology | Default effort |
|---|---|---|---|---|
| `coding` | Software engineering & implementation | Default full coding harness | Isolated implementation workers (default `swarm_prompt.md`) | User default |
| `research` | Literature synthesis, empirical analysis, peer review, publishing, proposals & tenders | `full` + `mcp_tools = "on-demand"` | Fan-out/fan-in: parallel scouts, delegated coding workers for analysis scripts, independent verifiers | `high` |
| `daily` | Project planning, fast email/calendar/session search, status reports & persuasive communication | Executive allow-list (`read`, `agentgrep`, `webfetch`, `websearch`, `gmail`, `calendar`, `schedule`, `memory`, `todo`, `conversation_search`, `session_search`, `batch`, `mcp`); blocks `bash`/`edit`/`write`/`apply_patch` | Fast, low-latency read-only batched lookups; external state stays read-only until approved | `medium` |

## Configuration (`config.toml`)

```toml
# Optional default mode when --mode is not passed
default_mode = "coding"

# Override fields on a built-in preset (unset fields are inherited)
[modes.research]
model = "gpt-6.2-astra"
max_tokens = 250000
require_approval_tools = ["send_email", "git_push"]

# Define a custom mode
[modes.editorial]
description = "Manuscript review and proposal editing"
read_only = true
mcp_tools = "on-demand"
reasoning_effort = "high"
system_prompt_append = "Check every factual claim against primary sources."
```

## Precedence

1. Explicit CLI flags (`--model`, `--tools`, `--tool-profile`, `--mcp-tools`) and explicit project/global `.jcode/system-prompt.md` or `.jcode/swarm-prompt.md` files always take precedence.
2. Active mode (`--mode <name>` or `default_mode`).
3. Global defaults in `config.toml`.

## Harness API

`CreateSession` accepts an optional `mode` field (`Option<String>`) so desktop, mobile, and external harness clients can request a named mode when creating sessions.
