# Adaptive Work Modes (`auto`, `single`, `multi`, `team`)

`auto` is the default mode (`/mode auto`). It keeps the current session model as the Main Agent (Lead) with zero extra LLM selector session, evaluates task complexity, independence, cost, latency, and known quota deterministically, and dynamically selects `single`, `multi`, or `team` at safe checkpoints without fabricating unknown prices or quotas.

Use `/mode auto`, `/mode single`, `/mode multi`, or `/mode team` to switch modes directly, or `/mode` to open the interactive picker. Use `/mode set dynamic-switching <true|false>` to control checkpoint mode transitions. The Lead always owns review, integration and verification, and small or tightly coupled tasks run directly with no Workers.

When Auto selects `single`, the Lead implements the task itself and the turn completes without `work_mode plan`, because no Worker proposals need review. Auto selections of `multi` or `team`, and every explicit `multi`/`team` run, still require mandatory quality gates before the run can be verified. If Auto selects `single` but delegated Worker tasks exist, the gate requirement stays in force until those tasks are resolved.

## Which models ran?

- `/mode status` separates the configured Lead, fallback Leads, and Worker pool from the active or last Lead and each Worker's selected and last attempted route. A selected route is not proof a request ran. A Worker with no attempts can be pending, cancelled, or handed back to the Lead.
- Exact selectors are `api-method::routed-model`, optionally with an account alias such as `@work`. The API method distinguishes providers and authentication routes (for example, `openai-oauth` and `openai-api-key`). `/mode routes` lists the current host's available selectors. Filter it with a provider or model name.
- Use `/mode set lead <route>` and `/mode set worker-pool <route> …` to choose exact routes. An empty Worker pool makes eligible catalog routes available to automatic routing, subject to billing policy and availability. If you want to prevent metered routes, use `/mode set billing subscription-only` or `free-only` and verify the eligible routes on that host.

## What did the checks prove?

`/mode status` shows the exact command for each declared gate and its result. A running gate shows its background task ID when available. A command must exit with code 0 to pass; an absent exit code is not a pass. A workspace change can stale the evidence and require a rerun. Background commands are not silently treated as successful just because the tool returned output.

- **Verified:** all declared mandatory gates passed and Worker proposals were resolved.
- **Blocked:** the Lead explicitly saved a reason it could not complete the request. This preserves the plan, pending work, and evidence without treating it as verified. Headless execution still returns an error.
- **Incomplete:** the turn ended without satisfying its completion requirements. Check the listed gate results and Worker states before resuming.

Send a follow-up prompt to resume the same plan. To begin unrelated work in the same session, run `/mode new confirm` when no turn or gate is running. This archives the previous run and its result on the session host, leaves project files and chat history unchanged, and starts with a clean plan on the next prompt. The archive ID is returned by the command. Starting a separate session is another way to keep plans independent.
