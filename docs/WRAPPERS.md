# jcode wrapper / scripting guide

This document describes the non-interactive CLI surface intended for wrappers, scripts, and other tools that invoke `jcode`.

## Recommended flags

Use these flags by default in wrappers:

```bash
jcode --quiet --no-update --no-selfdev ...
```

- `--quiet` suppresses non-error CLI/status chatter
- `--no-update` avoids update-check noise/work
- `--no-selfdev` avoids repository auto-detection changing runtime behavior

## Discover available models

List model names that can be passed to `-m/--model`:

```bash
jcode --quiet model list
jcode --quiet model list --json
jcode --quiet --provider openai model list --json
```

To list reasoning levels for a particular selection, use `jcode --provider openai --model gpt-5.4 model list --efforts`. Add `--json` for an ordered array of strings. An empty array means the provider advertises no levels. Without `--efforts`, the JSON model report includes `available_efforts` and the current `reasoning_effort` for `selected_model`. Plain `model list` still prints model names only.

## Discover providers and current selection

List provider IDs you can pass to `-p/--provider`:

```bash
jcode --quiet provider list
jcode --quiet provider list --json
```

Inspect the currently requested and resolved provider/model selection:

```bash
jcode --quiet provider current
jcode --quiet --provider openai --model gpt-5.4 provider current --json
```

Verbose human summary:

```bash
jcode --quiet model list --verbose
```

## Run one prompt and return JSON

```bash
jcode --quiet run --json "Reply with exactly OK"
```

## Stream one prompt as NDJSON

```bash
jcode --quiet run --ndjson "Reply with exactly OK"
```

Typical event types:

- `start`
- `connection_phase`
- `connection_type`
- `text_delta`
- `text_replace`
- `tool_start`
- `tool_input`
- `tool_exec`
- `tool_done`
- `tokens`
- `service_tier`
- `done`
- `error`

The final `done` event and `run --json` result include the assembled text and
two different usage scopes:

- `usage` keeps the latest provider request's counts for compatibility. Live
  `tokens` events are snapshots, not deltas. They may repeat or be revised.
  Optional `cache_write_ttls.five_minutes` and `cache_write_ttls.one_hour` are
  parts of `cache_creation_input`, not additional tokens.
- `run_usage` sums the recorded assistant requests from this invocation,
  including tool rounds and automatic follow-ups but not resumed history.
  It is `null` for remote agent loops or if a request has missing or partial
  usage. Older versions omit the field. Never substitute `usage` for an
  explicit `null`. A `null` metric means it was not available for every
  request, not zero. Retries and discarded calls may not be recorded.

`input_tokens` uses the provider's convention. For example, OpenAI includes
cache reads in input while Anthropic reports them separately. Use
`run_usage.prompt_tokens` for the full prompt count when available. Do not
add cache counters to it. The latest `usage` and each live `tokens` snapshot
can also include `prompt_tokens` and `pricing`. A later snapshot replaces the
previous one for that request, even if the text has already ended.

In CLI JSON and NDJSON, `pricing` can be `{"status":"metered","nanos":0}`
(explicit zero), `{"status":"unpriced"}` (no estimate), or
`{"status":"partial"}` (incomplete or ambiguous counters, possibly zero
placeholders). Absent pricing is not evidence of a free response. CLI nanos
are JSON integers, unlike the decimal strings on the public harness wire.

`run_usage.metered_cost_nanos` is an estimated API-equivalent value in
billionths of a US dollar, not a bill. It is omitted unless every recorded
request has a known metered value. Missing prices do not mean a zero cost.

### Service-tier evidence

When the provider reports a tier, `service_tier` events include `requested`,
`tier` (the raw provider report), and `report_status`. The final `done` event
also includes `requested_service_tier`, `reported_service_tier`, and
`service_tier_report_status`. Status values compare metadata only:

- `not_reported`: no tier report was received.
- `unresolved`: the provider reported `auto`, not a resolved tier.
- `reported_match`: the requested and reported tier agree, including known aliases.
- `reported_mismatch`: the requested and reported tier differ.

`served_service_tier` remains a compatibility alias for `reported_service_tier`.
Despite its older name, it is **not independent verification** of backend
routing or billing. Subscription-backed Codex responses can report `default`
even when controlled measurements show different speed behavior for requested
tiers. Do not infer a confirmed downgrade, an applied Ultrafast tier, or a billing
rate from throughput or that field alone. Preserve the raw report and request
separately. Provider support can correlate requests using the allowlisted
`request_id` / `oai_request_id` fields in Jcode's stream lifecycle logs.

Example shape:

```json
{
  "session_id": "session_...",
  "provider": "OpenAI",
  "model": "gpt-5.4",
  "text": "OK",
  "usage": {
    "input_tokens": 123,
    "output_tokens": 7,
    "prompt_tokens": 123,
    "pricing": {"status": "unpriced"},
    "cache_read_input_tokens": 0,
    "cache_creation_input_tokens": null
  },
  "run_usage": {
    "input_tokens": 123,
    "output_tokens": 7,
    "prompt_tokens": 123,
    "cache_read_input_tokens": 0,
    "cache_creation_input_tokens": null
  }
}
```

### ACP prompt usage

ACP v1 `usage_update.used` reports the current normalized prompt, not a
running sum. The prompt response's `usage` totals observed attempts after
acknowledgment, including measured retries. `inputTokens` already includes
cache reads and writes. Only add `outputTokens` to obtain `totalTokens`.
Incomplete or overflowing token totals are omitted. Each cache breakdown
requires coverage across attempts. Extended and full profiles may include
`usage._meta.jcode.meteredCostNanos` as a decimal string when all observed
attempts have estimates. This is not a session charge or an ACP `cost`.

## Inspect authentication state

```bash
jcode --quiet auth status
jcode --quiet auth status --json
```

JSON output includes:

- `any_available`
- `providers[]`
  - `id`
  - `display_name`
  - `status`
  - `method`
  - `auth_kind`
  - `recommended`

## Inspect build/version details

```bash
jcode --quiet version
jcode --quiet version --json
```

JSON output includes:

- `version`
- `git_hash`
- `git_tag`
- `build_time`
- `git_date`
- `release_build`

## Notes

- JSON commands are designed so the intended machine-readable result is printed to `stdout`
- With `--quiet`, wrapper-oriented commands should keep `stderr` empty unless there is a real warning/error
- `jcode model list` and `jcode run --json` do not require the TUI
- `jcode model list` does not require an already-running shared server
