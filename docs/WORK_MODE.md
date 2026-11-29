# Adaptive Work Modes (`auto`, `single`, `multi`, `team`)

`auto` is the default mode (`/mode auto`). It keeps the current session model as the Main Agent (Lead) with zero extra LLM selector session, evaluates task complexity, independence, cost, latency, and known quota deterministically, and dynamically selects `single`, `multi`, or `team` at safe checkpoints without fabricating unknown prices or quotas.

Use `/mode auto`, `/mode single`, `/mode multi`, or `/mode team` to switch modes directly, or `/mode` to open the interactive picker. Use `/mode set dynamic-switching <true|false>` to control checkpoint mode transitions. The Lead always owns review, integration and verification, and small or tightly coupled tasks run directly with no Workers.

When Auto selects `single`, the Lead implements the task itself and the turn completes without `work_mode plan`, because no Worker proposals need review. Auto selections of `multi` or `team`, and every explicit `multi`/`team` run, still require mandatory quality gates before the run can be verified. If Auto selects `single` but delegated Worker tasks exist, the gate requirement stays in force until those tasks are resolved.

## Which models ran?

- `/mode status` separates the configured Lead, fallback Leads, and Worker pool from the active or last Lead and each Worker's selected and last attempted route. A selected route is not proof a request ran. A Worker with no attempts can be pending, cancelled, or handed back to the Lead.
- Exact selectors are `api-method::routed-model`, optionally with an account alias such as `@work`. The API method distinguishes providers and authentication routes (for example, `openai-oauth` and `openai-api-key`). `/mode routes` lists the current host's available selectors. Filter it with a provider or model name.
- Use `/mode set lead <route>` and `/mode set worker-pool <route> …` to choose exact routes. An empty Worker pool makes eligible catalog routes available to automatic routing, subject to billing policy and availability. If you want to prevent metered routes, use `/mode set billing subscription-only` or `free-only` and verify the eligible routes on that host.

## Worker value and cost

Automatic Worker selection ranks only facts the host can observe. It is economical first, but it never picks a model that cannot do real work, and it compares every vendor rather than defaulting to one.

1. Reliability comes first: routes in an exhausted shared-quota group or with recorded failures are demoted before cost or capability.
2. The cheapest usable price band wins. Free routes and already-included subscription or included-quota plans share the lowest band because their marginal cost per request is about zero. Metered routes are grouped into doubling bands over the reference request of 25,000 uncached input tokens and 5,000 output tokens, so a route that costs roughly twice as much must be clearly better to win. A route whose price is unknown, low confidence, or missing an input or output rate ranks after every route with a trusted price.
3. Within a band, real quality evidence decides: Lead-accepted work at the same task complexity ranks ahead, because completed and integrated tasks are the only proof of comparable output quality; proposals awaiting review, failed attempts, and handoffs are not evidence.
4. Concurrent load spreads parallel tasks across comparable routes.
5. Capability then picks the strongest model the band offers. Jcode's curated best-first catalogs rank Claude and OpenAI models; models from other vendors stay eligible with a vendor-family score and the newest generation per vendor, and win whenever their price band is cheaper. A curated route wins an otherwise equal tie because it has known generation ordering.
6. Observed latency breaks the remaining ties.

Very small models (mini, nano, tiny, lite, small, spark, or under about 20B parameters) are never auto-selected: they are not a dependable Worker for real coding work. If only such routes are available, the Lead implements the task itself instead of delegating it to a weak model.

Omit `route` on `work_mode delegate` so this ranking applies. Pass an exact route only when a task needs a specific model; an explicit route bypasses automatic selection. `/mode status` shows the selected and last attempted route, so check it before assuming a cheaper route ran.

## Worker quota and substitutes

Before admitting a Worker attempt, Multi-Agent can switch when a fresh Claude or OpenAI OAuth account quota shows less than 5% remaining and a compatible route has measured headroom in a separate account. The same model takes priority. A Worker can continue on its selected route while it has quota and a comparable replacement with measured headroom is unavailable. Routes with missing quota data use provider-error recovery.

Automatic recovery after a provider limit also requires the same model or an approved substitute, subject to the Worker pool, billing policy, and existing retry limits. If the selected Worker cannot continue and no suitable route remains, the Lead takes over. Worker proposals still require Lead review and the original quality gates.

Use `/mode set worker-substitutes <source-route> <replacement-route> …` to approve different models for a specific source. Use exact selectors from `/mode routes`. Approval applies in the direction you specify. To remove a source's approvals, use `/mode set worker-substitutes <source-route> clear`.

## What did the checks prove?

`/mode status` shows the exact command for each declared gate and its result. A running gate shows its background task ID when available. A command must exit with code 0 to pass; an absent exit code is not a pass. A workspace change can stale the evidence and require a rerun. Background commands are not silently treated as successful just because the tool returned output.

- **Verified:** all declared mandatory gates passed and Worker proposals were resolved.
- **Blocked:** the Lead explicitly saved a reason it could not complete the request. This preserves the plan, pending work, and evidence without treating it as verified. Headless execution still returns an error.
- **Incomplete:** the turn ended without satisfying its completion requirements. Check the listed gate results and Worker states before resuming.

Send a follow-up prompt to resume the same plan. To begin unrelated work in the same session, run `/mode new confirm` when no turn or gate is running. This archives the previous run and its result on the session host, leaves project files and chat history unchanged, and starts with a clean plan on the next prompt. The archive ID is returned by the command. Starting a separate session is another way to keep plans independent.
