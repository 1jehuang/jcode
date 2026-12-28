# jcode Telemetry Worker

Cloudflare Worker that receives anonymous telemetry events from jcode.

The headline number is **Total users**: distinct, non-CI `telemetry_id`s that
ever installed jcode OR did meaningful work in it. Run it with:

```bash
wrangler d1 execute jcode-telemetry --remote --file=users.sql
```

## Private model-provider OAuth account telemetry

This worker also receives identifiable OAuth account email telemetry, separately
from anonymous event analytics. Client telemetry opt-out and the one-time status
notice are handled by the client, not this worker. Only model providers
`anthropic`, `openai`, `gemini`, `copilot`, and `antigravity` are accepted.
Clients map aliases such as Claude/Codex/GitHub to these canonical labels.
Do not send tokens, refresh tokens, JWTs, API keys, OAuth callback parameters,
provider profile bodies, or unrelated Gmail/calendar/MCP identities.

Protocol:

- `POST /v1/oauth-account/check` accepts exactly `{id, provider, email_hash}`.
  `id` is an installation UUID. `email_hash` is the lowercase 64-character
  SHA256 hex digest of the UTF-8 bytes of `email.trim().toLowerCase()`.
  Returns only `{installation_known, email_tracked}` booleans. Known means
  that UUID exists in `events`, retained `daily_active_users`, or
  `oauth_accounts`. Tracked means the candidate provider/digest is stored
  **for this installation**, never global account membership.
- Clients preflight before sending raw email. The notice eligibility condition
  is `installation_known && !email_tracked`; raw upload occurs after the client
  has handled any required notice. New installations may upload without a
  notice. This known-install check is not an upload authorization mechanism.
- `POST /v1/oauth-account` accepts exactly `{id, provider, email, email_hash?}`.
  Email is trimmed/lowercased and validated as a bounded ASCII mailbox with
  a dotted domain (254 characters maximum, 64-character local part).
  If supplied, the digest must match the server-computed SHA256 value.
  The insert is atomically deduplicated by installation/provider/digest.
  Successful inserts and duplicates both return opaque `{ok:true}`.

Both endpoints require JSON POST bodies capped at 1 KiB, reject unknown fields,
refuse browser Origin headers and CORS preflights, and return `Cache-Control:
no-store`. Neither emails nor digests enter ordinary events, Firehose, response
bodies, or application logs. A SHA256 email digest is **identifiable private
data**, not anonymization. Installation UUIDs are correlation identifiers, not
credentials: anyone who possesses a UUID could probe that installation's
account presence. Installation-scoped lookup and opaque upload responses avoid
global email enumeration, but do not authenticate a caller or prove email
ownership. Before enabling publicly, operators should review edge abuse/rate
limits for these paths without introducing IP or request-body application logs.
Do not reuse the permissive anonymous-event CORS policy here.

Migration `0030_oauth_accounts.sql` and `npm run migrate:oauth-accounts` add the
private table and lookup indexes. The command targets production, so run it
only during an explicitly authorized rollout before deploying the worker.
No deployment or remote migration is required to run `npm test`.

### OAuth account retention and deletion

The existing nightly cron deletes private account records older than 90 days
from `created_at`, in bounded batches. Repeated uploads do not refresh expiry.
A maintenance backlog or cron failure can delay physical deletion, so monitor
cron health and use a narrowly scoped private-data operation for urgent
requests. After expiry or explicit deletion, server tracking is forgotten;
clients may still have their own upload/notice markers. This worker has no
public list, export, or deletion endpoint.

Delete records by installation ID with a parameterized private D1 operation:
`DELETE FROM oauth_accounts WHERE telemetry_id = ?`. Verify the corresponding
`SELECT COUNT(*)` is zero. For an account-wide deletion request, remove matching
provider/digest rows across all installations, including any historical copies.
Only authorized operators may compute or use the digest for that operation.
The digest and raw email must be deleted together, not merely redact `email`.
Access to this table must be private and least-privilege, excluded from ordinary
anonymous analytics dashboards and exports. Coordinate deletion of backups or
copies according to their retention policy. Ordinary telemetry-event pruning
or client opt-out does not retroactively remove these account records.

## Storage architecture

Events are dual-written to two stores with different jobs:

1. **Workers Analytics Engine firehose** (`jcode_telemetry_firehose` dataset):
   every event, written first. Time-series store with no database size cap and
   ~90-day retention (adaptive sampling on reads; `index1` is the
   `telemetry_id`, so per-user sampling stays accurate). This is the primary
   store for high-volume raw analysis (`turn_end`, `session_start`,
   `onboarding_step` volume) and the safety net: telemetry keeps recording
   even when D1 is full. Column mapping lives in `FIREHOSE_SCHEMA` in
   `src/worker.js` and is **append-only** (never reorder or repurpose a
   position). Query it via the [Analytics Engine SQL API](https://developers.cloudflare.com/analytics/analytics-engine/sql-api/):
   ```bash
   # Requires an API token with Account Analytics read. Example: auth failure
   # reasons over the last 7 days (blob9=auth_provider, blob11=auth_failure_reason).
   curl -s "https://api.cloudflare.com/client/v4/accounts/<ACCOUNT_ID>/analytics_engine/sql" \
     -H "Authorization: Bearer $CF_ANALYTICS_TOKEN" \
     -d "SELECT blob9 AS provider, blob11 AS reason, SUM(_sample_interval) AS n
         FROM jcode_telemetry_firehose
         WHERE blob1 = 'onboarding_step' AND blob8 = 'auth_failed'
           AND timestamp > NOW() - INTERVAL '7' DAY
         GROUP BY provider, reason ORDER BY n DESC"
   ```
2. **D1** (`jcode-telemetry` database): the durable relational store for
   identity anchors (`install`, `feedback`), auth/lifecycle events, the
   `daily_active_users` rollup, and a retention-pruned raw tail of the
   high-volume events (see `RETENTION_DAYS`). All the dashboard SQL in this
   repo (`users.sql`, `dau.sql`, `geo.sql`, `health.sql`) reads D1.

Separately consented full transcripts do not enter either firehose or the
ordinary `events` table. `POST /v1/transcript` writes the JSON body to the
private `TRANSCRIPTS` R2 bucket and writes metadata to `transcript_uploads`.
Create the bucket before deployment and configure a 30-day lifecycle deletion:

```bash
npx wrangler r2 bucket create jcode-consented-transcripts
npm run migrate:transcript-uploads
```

The bucket must remain private. Deployment alone does not create the lifecycle
rule; configure it in Cloudflare before enabling the program in a release.

### Transcript access and deletion operations

Treat transcript access as a production-data operation. Do not expose the R2
bucket publicly, copy transcript bodies into logs, or query them from ordinary
analytics dashboards. Use an account with narrowly scoped R2 read access and
record the reason and upload ID for every manual read.

To remove one upload, first look up its private object key, delete the R2 object,
then delete the metadata row. Verify both stores no longer contain it:

```bash
npx wrangler d1 execute jcode-telemetry --remote --command \
  "SELECT object_key FROM transcript_uploads WHERE upload_id='<UPLOAD_ID>'"
npx wrangler r2 object delete \
  "jcode-consented-transcripts/<OBJECT_KEY>" --remote
npx wrangler d1 execute jcode-telemetry --remote --command \
  "DELETE FROM transcript_uploads WHERE upload_id='<UPLOAD_ID>'"
```

For deletion by installation telemetry ID, enumerate every `upload_id` and
`object_key` first, delete every R2 object, then delete the matching D1 rows.
Never delete the metadata first because that loses the keys needed to locate
the private objects. The 30-day R2 lifecycle is the backstop, not a substitute
for explicit deletion requests.

### D1 size self-defense

D1 hard-caps databases at 10 GB on Workers Paid (500 MB on Free). The first
5 GB of account-wide paid storage is included, and storage beyond that is
billed pay-as-you-go. The worker uses an 8 GB soft limit, leaving 2 GB of
headroom for pruning to catch up before the 10 GB hard cap. At the old free-plan cap every insert failed and
telemetry silently stopped (June 2026: ~3 days lost). Defenses, in order:

- The worker observes `meta.size_after` on event writes and scheduled size
  checks. Past the soft budget limit (`D1_SOFT_LIMIT_BYTES`) it
  triggers an **emergency prune** (halved retention windows, rate-limited to
  one per 10 minutes per isolate) instead of waiting for the hourly cron.
- A recognized SQLITE_FULL-class error can also trigger an emergency event
  prune. This does not free space held by old usage receipts.
- Hourly retention gives each event family its own bounded deletion budget,
  so a busy `turn_end` family cannot starve `session_start` or later families.
  Each family gets two 2,000-row batches per hour (up to 96,000 expired rows
  per day), about four times the busiest raw family's measured 24,199 daily
  events on November 13, 2026. This is measured headroom, not unlimited scaling.
  Attribution expiry uses bounded detail-driven indexed lookups instead of
  materializing old IDs from the entire event history.
  The separate 04:17 UTC nightly job still performs account expiry, activity
  repair and model-price synchronization once per day.
- Every five minutes a separate job expires only main-database usage receipts
  older than eight days, beyond the seven-day client replay window. It uses
  the creation-time index in batches of 250, spaced 1.7 seconds apart. This
  limits the job to 1,500 candidates per ten-second window. It stops on a
  short batch or after 160 batches, and starts no query more than 280 seconds
  after the scheduled tick. An overload gets one retry after the cooldown if
  time remains. It never changes usage totals or shortens
  the receipt window under pressure. Check the oldest receipt with
  `SELECT datetime(min(created_at), 'unixepoch') FROM usage_report_ledger`.
  Deploy the handler before adding its trigger. Remove that trigger before
  rolling back to a version that treats every tick as event maintenance.
- Both the main and bulk databases are independently observed and protected.
  Scheduled retention re-checks both sizes and escalates a pressured database
  using its existing emergency policy.
- Ordinary events can return `{ok, durable:false, firehose:true}` when D1
  fails. Usage reports instead return 503 until storage confirms the receipt.
  A firehose write alone cannot release a client's durable outbox entry.
- `GET /v1/health` retains the existing soft-limit fields and additionally
  reports the hard cap and bulk pressure. The 8 GB soft limit is a cleanup
  guardrail, not D1's 10 GB hard capacity.

**Usage reports returning 503:** Check the main database over several
five-minute ticks. This read-only query measures the last completed UTC
interval, capped at 40,000 new receipts. A duplicate ACK is not a new receipt.

```sql
SELECT count(*) AS receipts FROM (
  SELECT created_at FROM usage_report_ledger INDEXED BY idx_usage_report_ledger_created
  WHERE created_at >= (unixepoch() / 300) * 300 - 300
    AND created_at <  (unixepoch() / 300) * 300
  LIMIT 40000
);
```

Compare the oldest receipt, new receipts, `/v2/usage` 503s and the gateway's
pending file count together. An advancing oldest timestamp alone does not mean
the backlog is draining. Do not run a second cleanup job against a busy store.

**Raw event retention**, from `telemetry-worker/`:

```sh
# Read-only live health, no credentials required.
node scripts/run-retention.mjs
# Writes to both stores. Can trigger emergency (halved) event windows.
# This hourly pass does NOT run usage receipt expiry.
# Uses CLOUDFLARE_API_TOKEN or the current Wrangler OAuth login.
node scripts/run-retention.mjs --apply
```

The catch-up runner reuses the worker's scheduled handler instead of keeping a
second deletion policy. It backs off on D1 overload (code 7429) and circuit-breaks
an exhausted database after bounded retries rather than flooding it. Its summary
reports changed rows, failures and retries, and failures produce a nonzero exit.
It does not migrate databases or delete permanent lifecycle anchors.
Check failures and the oldest retained events before considering another pass.
A stable reported size immediately after cleanup is not by itself evidence of
failure. Verify expired-row counts, continued ingestion, and subsequent size
observations together.

Do not rely on manual `VACUUM` to recover capacity. If retention can no longer
keep up or durable history approaches the budget, plan a verified migration or
new shard (create the database, copy and verify live rows, then update bindings).
Do not repoint a binding before its schema and required data are ready.

## Setup

1. Install wrangler: `npm install`

2. Create D1 database:
   ```bash
   wrangler d1 create jcode-telemetry
   ```

3. Update `wrangler.toml` with the database ID from step 2

4. Initialize schema:
   ```bash
   wrangler d1 execute jcode-telemetry --file=schema.sql
   ```

### Migrating an existing database

If your production database was created before the latest telemetry fields were added,
apply all remote migrations:

```bash
wrangler d1 execute jcode-telemetry --remote --file=migrations/0001_expand_events.sql
wrangler d1 execute jcode-telemetry --remote --file=migrations/0002_transport_metrics.sql
wrangler d1 execute jcode-telemetry --remote --file=migrations/0003_usage_expansion.sql
wrangler d1 execute jcode-telemetry --remote --file=migrations/0004_telemetry_phase123.sql
wrangler d1 execute jcode-telemetry --remote --file=migrations/0005_workflow_turn_telemetry.sql
```

(...and so on through the latest numbered migration; each also has an
`npm run migrate:<name>` alias, see Ops helpers below. The newest is
`migrations/0026_concurrency_tracking.sql` / `npm run migrate:concurrency`.)

Then redeploy the worker:

```bash
npm run deploy
```

5. Deploy:
   ```bash
   npm run deploy
   ```

6. Set up custom domain (optional): point `telemetry.jcode.dev` to the worker in Cloudflare dashboard

### Ops helpers

```bash
# Apply schema catch-up migrations
npm run migrate:expand
npm run migrate:transport
npm run migrate:usage
npm run migrate:phase123
npm run migrate:workflow
npm run migrate:tokens
npm run migrate:dashboard-indexes
npm run migrate:feedback-text
npm run migrate:daily-active
npm run migrate:daily-active-backfill
npm run migrate:daily-active-ci
npm run migrate:detail-fields
npm run migrate:dau-full-backfill
npm run migrate:auth-failure-reason
npm run migrate:web-subscription
npm run migrate:discovery
npm run migrate:web-quality
npm run migrate:model-prices

# Run a dashboard query. These go through scripts/run-dashboard.mjs, which
# sends the file via `--command` instead of `--file`: wrangler's `--file` path
# is D1's *import* API and prints only "Rows read / Rows written / Database
# size", discarding the result set, so these panels used to render no data.
npm run health
npm run dau
npm run users
npm run token-value
npm run concurrency
```

## Reliable runtime concurrency

`npm run concurrency` (or `npm run concurrency -- --json`) runs `concurrency.sql`.
It reports **observed runtime Agent session peaks**, not people, active turns,
or the number of users simultaneously online. An installation ID is not a
person. Counts cover instrumented Agent lifetimes sharing a `JCODE_HOME` on one
host, including idle agents. They exclude old clients without the new guard,
other homes and other devices. Root means no parent. Child means a parent exists,
including manual splits/transfers as well as automated agents, not just swarm
workers. Root and child peaks are independent and must not be summed.

### Migration and rollout order

For an existing database already through migration 0025:

```bash
cd telemetry-worker
npm test
# Optional local D1 check, never point this at --remote:
npx wrangler d1 execute jcode-telemetry --local --file=schema.sql
npx wrangler d1 execute jcode-telemetry --local --file=migrations/0026_concurrency_tracking.sql
npx wrangler d1 execute jcode-telemetry --local --command="SELECT * FROM trusted_concurrency_events LIMIT 1"

# Production operations for the release coordinator, not automatic repair:
npm run migrate:concurrency
npx wrangler d1 execute jcode-telemetry --remote --command="PRAGMA table_info(concurrency_details)"
npm run deploy
npm run concurrency
npm run health
curl -s https://telemetry.jcode.sh/v1/health
```

Migration 0026 is additive and repeatable. It creates `concurrency_details`,
`concurrency_event_quality` and `trusted_concurrency_events`. It does **not**
rewrite or backfill `events` or `session_details`. The separate detail table
avoids the nearly-full `events` column budget and stores both validated nullable
columns and parsed raw concurrency JSON, including presence/type distinctions.
Fresh installations get the same objects from `schema.sql`; do not run all old
ALTER migrations on top of the fresh schema. Redeploy after the migration because
existing worker isolates cache other schema columns. The new table's absence is
not cached. Confirm the `FIREHOSE_CONCURRENCY` Analytics Engine binding is enabled
and inspect worker logs for `concurrency detail write failed` after rollout.

**Trusted results initially have zero observations and NULL peaks/coverage until
corrected clients ship. This does not mean nobody multi-sessions.** Deploying
the database and worker cannot fix measurements made by old clients.

### Intake and trust contract

Only `event="session_concurrency"`, `concurrency_tracking_version=2`,
`concurrency_tracking_scope="runtime_agent_sessions"`, available=true events
can be trusted. Each has `phase="start"|"end"`, `agent_role="root"|"child"`,
a logical `session_id`, and a fresh `concurrency_session_id` for that runtime
incarnation. Starts are emitted when a guard is created. Ends are emitted when
it finishes. A crash can leave only a start, which is not an end peak.

Validation requires JSON numeric safe integers, without coercion or clipping:

- `max_concurrent_sessions >= active_sessions_at_start >= 1`.
- `other_active_sessions_at_start = active_sessions_at_start - 1`.
- JSON boolean `multi_sessioned = (max_concurrent_sessions > 1)`.
- Root/child start counts are nonnegative, sum to the total, and include the
  reporting agent's own role.
- Each role peak is at least its start count, at most the total peak, and the
  sum of independent role peaks is at least the total peak.
- On a start event, each peak equals its corresponding start count.
- Runtime `is_ci` is an explicit JSON boolean. CI events are excluded from
  trusted reports, while CI-built release binaries are not automatically CI.

The only numeric ceiling is JavaScript's exactly representable integer limit
(9,007,199,254,740,991). Unsafe integers are quarantined, never capped to a
plausible value. Raw JSON is the **parsed** payload, not original wire bytes.
Missing fields, explicit null and zero remain distinguishable. Invalid metrics
do not reject an otherwise valid parent event. They receive `quality=invalid`
and a reason, with their parsed input retained in `raw_json`. Other statuses
include missing_version, legacy_version, unsupported_version, legacy_scope,
missing_fields and unavailable. Existing lifecycle rows without new details are
legacy_unclassified. Dedicated events whose detail write failed are missing_detail.
SQL rechecks the invariants and labels inconsistent stored data invalid_storage.
“Trusted” means versioned and structurally validated, not authenticated or immune
to malicious reporting. This is an anonymous unauthenticated endpoint.

Old `session_start`/`session_end`/`session_crash` fields remain raw/untrusted even
if an event claims v2. Their historical source was a process-global singleton,
not one measurement per logical Agent. New clients may explicitly report
scope=legacy_process_global, available=false with numeric fields omitted. No
missing count is synthesized as zero in newly received compatibility details.

### Coverage and interpretation

The report uses the last 30 days by **server receipt time**. End peaks may cover
time before that window. It shows all legacy and dedicated quality/CI buckets,
dedicated non-CI event validation coverage, invalid reasons, starts without ends
and ends without starts. Missing/unavailable/legacy events and runtime CI never
enter peak summaries. Coverage is among received events, not the fraction of
all installed clients or real sessions observed.

Session peaks deduplicate end observations by installation + runtime incarnation.
Starts without a trusted end are excluded from peak estimates. A valid end
without a start in the window is included and separately counted. Per-install
peaks are the highest observed trusted end peak per installation, not an exact
continuous concurrency series or synchronized global peak. Session-weighted
and installation-weighted averages have different denominators. Reporting loss,
crashes and uninstrumented clients can bias both. The raw history has **no exact
repair** because it did not record the required identities/lifetimes.

Known severe legacy anomaly from the September 2026 investigation: a 30-day
reported peak reached **85,318**. Release 0.81.4 also had **2,852 of 7,877**
seven-day reports above 100, with a peak of **1,967**, so this was not merely CI.
Those counts are preserved for audit but must not be quoted as reliable
concurrency. Do not “correct” them by choosing an arbitrary cap.

### Storage failure and retention

For dedicated events, `firehose:true` refers only to the dedicated
`jcode_concurrency_firehose` dataset, never the full main firehose which lacks
concurrency metrics. Its append-only schema is blob1..16 = event, event_id,
session_id, telemetry_id, version, os, arch, build_channel, country, raw_json,
quality, quality_reason, scope, phase, role, runtime incarnation. double1..11 =
tracking version, available, runtime is_ci, active_start, other_start, total_peak,
root_start, child_start, root_peak, child_peak, multi. index1 is telemetry_id.
Filter blob11='trusted', blob13='runtime_agent_sessions', double1=2, double2=1,
double3=0 and blob14='end' before aggregating end peaks from double6. Unknown or
invalid numeric copies use 0 because Analytics Engine has no NULL doubles;
the quality filter is mandatory and excludes those copies. JSON in blob10 preserves version,
scope, availability, runtime incarnation, phase, role, counts, booleans and
missing keys. Oversized points are not silently truncated: firehose:false is
reported while D1 can still retain the parsed payload. Analytics Engine is an
approximately 90-day sampled fallback, not part of the D1 report denominator.

Responses add `concurrency_durable` for relevant events. `durable:true` alone
means the parent event succeeded, not that the concurrency detail did. A missing
migration or detail write failure leaves the parent intact and returns
concurrency_durable:false. Retrying the same event can insert a missing detail
without rewriting an existing one. A dedicated event returns HTTP 503 (retryable)
if neither its detail nor complete firehose point succeeds, even when the parent
row was saved. Legacy lifecycle events do not fail over their concurrency detail.
Numeric copies are directly queryable with Analytics Engine SQL. Raw blob10 is
for audit, not a dependency on JSON-extraction support in that API.
Dedicated event rows are retained for 365
days (halved during emergency pruning), and their detail rows cascade on parent
deletion. Lifecycle detail rows follow their existing parent retention.

## Token value dashboards and source semantics

`npm run model-usage` reads the authoritative contract-v2 per-response
`daily_model_usage_v2` rollup (migration 0031) for clients that emit
`usage_report` with `usage_contract_version: 2`. New clients POST to `/v2/usage`,
which accepts only that event and contract version and rejects invalid bodies
before storage. Older servers return 404 so clients can retain reports for retry.
The existing `/v1/event` endpoint remains compatible with legacy reports. Its monthly rows
keep `agent`, `compaction`, and `sidecar` sources separate. These are distinct
response categories, not alternative copies of session totals. Input is already
normalized to **uncached, disjoint tokens** before ingestion, so total tokens are
input + output + cache read + cache creation. Do not subtract either cache bucket again,
regardless of `model_prices.input_includes_cache_read`. Exact `tokens` and
`unpriced_tokens` accompany rounded billion-token display columns. CI is excluded.
The old `daily_model_usage` rollup contains provider-native, mixed cache
semantics and is deliberately excluded. Do not backfill v2 by copying its
counters or silently combine the two contracts. V2 coverage starts with the
versioned client/server rollout, not the start of historical telemetry.

New reports add optional `requested_model` and `resolved_model` labels. The
requested label preserves the original request alias. Resolution is populated
only from a provider response, not inferred from pricing or alias mappings.
`model` is the effective response ID when resolved, otherwise the requested
label. Ingestion uses this effective ID for per-model aggregates and appends both
labels to the dedicated usage firehose. Migration 0032 adds the coarse
`daily_model_attribution_v1` rollup keyed by contract version, date, source,
provider, effective model, requested model, resolved model, build channel and CI.
It includes response counts and all token buckets. Empty resolution means
unknown. Both canonical usage and attribution aggregate atomically before all
model strings and token payloads are cleared from the receipt ledger. Metadata
is not stored per response. Reports without metadata remain accepted and create
no attribution rows. Neither historical aggregates nor session-end
`model_end` are rewritten as resolved IDs. Apply migration 0032 before deploying
the updated worker. Client integration and deployment are separate steps.

`npm run token-value` and `npm run token-value:daily` are **legacy session-end
estimates**, retained for historical context. They read only `session_end`, not
`turn_end`, `session_crash`, or response events. Session counters are attributed
to their final model/provider label and end date, so model switches, incomplete
sessions, missing final flushes and legacy process-global attribution cannot be
reconstructed. They are not authoritative per-response usage. **Never add their
totals to `model-usage` or union their rows with response usage**, even during a
rollout with mixed client versions. Keep the series separately labeled rather
than guessing a cutover or deduplicating unrelated granularities.

Lifecycle token fields are optional. A client that saw only a remote agent's
last response cannot supply complete turn or session counts. D1 preserves
absent or invalid counters as SQL `NULL` in `events` and `turn_details`, not
as measured zeros. Older rows written with zero defaults cannot be repaired
from those values. The main Analytics Engine firehose has numeric-only slots
for input, output and total, with zero placeholders and no cache buckets.
Do not use that stream as evidence of token coverage or as a second ledger.

Setup:

```bash
npm run migrate:model-prices   # creates model_prices (migration 0023)
npm run sync:model-prices      # fills it from https://models.dev/api.json
npm run token-value:fresh      # writes prices to D1, then runs the legacy dashboard
npm run token-value            # dashboard using prices already stored in D1
npm run token-value:daily      # legacy per-day estimates, in date order
npm run migrate:model-usage    # legacy response rollup table (migration 0027)
npx wrangler d1 execute jcode-telemetry --remote --file=migrations/0031_usage_report_receipts.sql
npx wrangler d1 execute jcode-telemetry --remote --file=migrations/0032_usage_model_attribution.sql
npm run model-usage            # authoritative v2 response rollup, stored D1 prices
```

**Read-only current prices (v2 only).** If D1 is full (error 7500) or a price
refresh failed, stored `model_prices` may be stale. The ordinary dashboards
warn on stderr but do not check freshness. From `telemetry-worker/` with Node
22.13+ (`node:sqlite`) and Wrangler read access, run:

```bash
npm run model-usage -- --current-prices
npm run --silent model-usage -- --current-prices --json
```

This covers **the previous UTC calendar month and the current month through
today**. One indexed D1 `SELECT` groups non-CI `daily_model_usage_v2` counts by
month, source, model, provider and which token buckets were used. No raw events,
session IDs or user records are fetched. The script downloads the models.dev
catalog without sending any labels, uses the shared resolver (including native
list rates), and runs `model-usage.sql` in local in-memory SQLite. It neither
reads nor writes D1 prices. An unavailable or too-small catalog, failed read or
truncated aggregate (limit 50,000 groups) fails the report instead of falling
back to stale prices.

These are **current list-price equivalents**, not historical rates or a repair
of missing usage. A missing rate for a used bucket leaves the whole affected
rollup row unpriced, without excluding rows that didn't use that bucket.
Inspect `unpriced_tokens` before quoting `list_usd`, even after a successful
price sync. The read-only option does not apply to legacy session estimates.

`npm run token-value:daily` is the plain time series when all you want is
"dollars per day": one row per day with the tokens, sessions, and distinct
users behind it. There is deliberately no per-user dollar column, because it
tracked tokens-per-user almost exactly (coefficient of variation 0.147 vs
0.142 over a 10-day sample): the blended rate per million tokens barely moves,
so it was the same series twice in different units.

`scripts/sync-model-prices.mjs` and the nightly worker share `src/model-pricing.js`.
They discover labels in `session_end` and both response rollups. This is label
discovery only, not a combined usage series. Current native GPT-5.6, GPT-6 and
Claude 5 releases enumerated in `NATIVE_LIST_RATES` use the CLI's published
standard, short-context reference prices, including supported dated snapshots.
Anthropic writes use the five-minute list rate. The rollups cannot reconstruct
request sizes, service tiers or cache retention premiums. Keep this table in
sync with `crates/jcode-provider-core/src/pricing.rs` and
`crates/jcode-base/src/provider/usage_pricing.rs` when prices change.

Other releases use models.dev rates after normalizing gateway labels such as
`cc/claude-opus-5`, `openai/gpt-5.6-sol`, `...-4-8@Anthropic` and `-xhigh`
effort suffixes. Unavailable or invalid bucket rates stay NULL, including cache
reads and writes. Refresh the full reporting window after changing a mapping:
an upsert repairs old inferred rates only on refreshed labels. The manual
default is 30 days (`--days=60` for the whole daily series), the nightly
default is three. Neither rewrites usage records.

To investigate missing prices without modifying production, export the full
unmatched-label list, ranked by volume, with the observed providers:

```bash
node scripts/sync-model-prices.mjs --dry-run --days=90 --report-json=unpriced.json
```

The report uses **non-CI contract-v2 responses** within the requested date
window (migration 0031). Legacy sessions and older rollups discover labels but
never add to coverage. Every used token bucket must have an explicit catalog
or free rate. A family guess is not coverage. Empty usage reports unknown
coverage. The report previews the current mapping, not historical billing.
`--dry-run` performs remote reads and writes the requested local report only.
Without `--dry-run`, the command still updates production prices as usual.

There are two distinct fixes for unmatched labels:

- Refresh prices for genuinely new public models. Verify gateway suffixes and
  canonical model identities before adding mappings. Names such as `qwen3.8`
  can refer to differently priced variants, so fuzzy matching is unsafe.
- Private aliases such as `Coding` or `mux/fast` need authoritative route/model
  metadata. A single alias can represent different models across installations.
  Do not assign a global price from the label alone. To make future accounting
  precise, capture the resolved provider/model and usage per request, including
  cache semantics, service tier and context tier. Session-end model labels
  cannot reconstruct model switches inside old sessions.

Three things to know before quoting the number:

- **Legacy cache accounting is provider-specific.** For OpenAI-compatible,
  Gemini and other inclusive transports, fresh input is `max(input - cache read
  - cache creation, 0)`. Claude and Bedrock inputs are already disjoint. The
  session's `provider_end` determines the convention even before a price sync
  and when the same model runs on different transports. A model price flag
  cannot establish the wire format. Missing or contradictory counters, unknown
  cache overlap, and hosted client mirrors count as `incomplete_sessions`.
  Known model or provider switches are not priced at the final label's rate.
  Never apply legacy corrections to the already disjoint response rollup.
- **It is list-price equivalent, not spend.** It is neither revenue, an actual
  bill nor COGS. Prices are current model-label mappings, not historical,
  provider-route, service-tier or context-tier billing records.
- **Unknown is not free.** A row is priced only when `price_kind` is `catalog`
  or `free` and every bucket used by that row has an explicit rate. Zero rates
  are valid. Missing rates for unused buckets do not affect coverage. A missing
  used rate makes the entire session/rollup row unpriced: it contributes tokens
  to `unpriced_tokens` but no dollars. No output-zero or cache-rate multiplier
  guesses are used. Known explicit free rows count toward coverage.

`priced_token_pct` (legacy panels) and `priced_pct` (legacy daily series) measure
fully priced token coverage, including known free traffic. A window with
incomplete sessions or no tokens has NULL coverage, not 100%. Token and dollar
sums are known subtotals. Incomplete session counts are actual window counts,
not scaled estimates, even for projected rows. `model-usage` exposes exact unpriced counts as
well as rounded billions. Dollar totals include only fully priced usage. A
group with no fully priced tokens reports NULL (blank in the table), not $0.
Mixed groups show the known subtotal alongside the count of omitted tokens.
Refreshing cannot resolve ambiguous private aliases by itself.

Legacy daily dates are UTC session-end dates. The headline windows are rolling
24 hours, 7 days and 30 days, not calendar-day approximations. The daily series
retains 60 days. Seven-day token averages preserve fractions and the 30-day
projection is only a flat-usage extrapolation, not a forecast or guaranteed floor.

Regression tests execute all three checked-in SQL files against in-memory
SQLite with migrations 0023, 0027 and 0031, including isolation from the legacy
response rollup:

```bash
node --test test/token-value.test.mjs test/model-pricing.test.mjs
```


## Prompt-user dashboard

`npm run prompt-users` uses the strict product definition requested for user
metrics: one distinct non-CI machine that ran at least one prompt. It reports
rolling prompt DAU and WAU from the union of `turn_end` and prompted lifecycle
rows, including in-flight or unclosed sessions. Since raw `turn_end` rows have
30-day retention, monthly growth and the all-time lower bound use durable
`session_end` / `session_crash` rows with `had_user_prompt > 0` so both monthly
windows have equivalent coverage.

## Reading DAU without fooling yourself

`npm run dau` leads with `headline_users_24h` (= `meaningful_release_24h_noci`):
real users, release channel, CI excluded. Use that number.

Two traps the panel now guards against:

- **Partial day.** The `today` tiers cover a partial UTC day, so every morning
  they look like a cliff. `day_elapsed_pct` plus `release_users_sofar` /
  `..._yday` / `..._7d` compare today against the *same clock window* on prior
  days, and `pace_vs_yday` / `pace_vs_7d` are the ratios (>1.0 = ahead). These
  are same-window comparisons, not extrapolations, because DAU is a distinct
  count and does not scale linearly with elapsed time.
- **Dev-build traffic.** `debug` and `git_checkout` ids are overwhelmingly
  throwaway: a `session_start` and an `onboarding_step`, no `session_end`
  (7-day completion ratio 0.02 for `debug` vs 0.21 for `release`). Their volume
  swings ~5x day to day, which is enough to make a flat week look like
  alternating spikes and cliffs in any raw-id metric. `dev_build_24h` tracks
  them so the swing is visible instead of silently moving the headline.

This is also why the overall `lifecycle_completion_ratio` in `health.sql` is
low: it is a blend across channels, and the dev channels drag it down.

Release's own ratio was ~0.25 for a separate reason: `begin_session` replaced
a live in-process session without ending it, so every superseded session's
`session_start` was orphaned. Those now emit a `session_end` with
`session_stop_reason = 'superseded'`. Expect the release ratio to climb as
clients upgrade, and expect `superseded` to be a large share of ends: it means
one process opened several sessions, not that anything failed.

## Event types

CLI events (sent by jcode itself): `install`, `upgrade`, `auth_success`,
`onboarding_step`, `feedback`, `session_start`, `turn_end`, `session_end`,
`session_crash`.

### Website analytics and quality events (migrations 0016 and 0018)

Sent by the beacon on `https://jcode.sh` (and the
`https://solosystems.pages.dev` preview). The browser mints an anonymous
`visitor_id` UUID in localStorage; the worker uses it as the telemetry id and
fills in `version`/`os`/`arch` defaults, so the beacon payload can stay tiny.
Web-only fields are stored in the `web_details` table (keyed by `event_id`,
like `session_details`/`turn_details`) because `events` is near D1's
100-column cap.

- `web_pageview`: `path`, `referrer`, `visitor_id`, `utm_source`,
  `utm_medium`, `utm_campaign`
- `web_cta_click`: `path`, `cta` (e.g. `plus_early_access`,
  `flagship_early_access`, `install`), `visitor_id`, `session_id`, `pageview_id`.
  Install actions also carry a per-click random `conversion_id`, CTA `placement`, and
  `install_method`.
- `web_vital`: `path`, `visitor_id`, standard `metric_name` (`CLS`, `FCP`,
  `INP`, `LCP`, or `TTFB`), finite nonnegative `metric_value`, and `rating`
  (`good`, `needs-improvement`, or `poor`). Values are capped at 10 for CLS
  and 300000 ms for the other metrics. D1 retention is 30 days.
- `web_error`: `path`, `visitor_id`, and coarse `error_kind` (`script`,
  `promise`, or `resource`). Error messages, stacks, filenames, and URLs are
  never stored. D1 retention is 90 days.

### Install conversion funnel (migration 0020)

The website mints an opaque UUID only when an install/download CTA is used and
browser DNT/GPC is not active. For the shell path, the same UUID is carried by
the copied `/install?conversion_id=...` command, injected into the installer,
persisted locally with mode 0600, and attached to the existing post-install
`install` event. The CLI consumes it after a successful send and deletes any
unconsumed token older than 90 days. It is not an account or telemetry ID and
contains no browsing content.

`install_funnel` stages are `command_copy`, `script_request`,
`installer_start`, and `installer_finish`, with `success`/`failure` outcomes.
The existing `install` event receives an `install_details` row with stage
`first_run`. Installer failures retain only a coarse stage label, never command
output, paths, hostnames, or error messages. The scheduled retention job nulls
the cross-system `conversion_id` in both web and install details after 90 days.

Run `npm run conversion` for visitor/session-to-intent rates, copy, script retrieval,
installer success, first-run conversion, stage latency, campaign/path/placement
splits, platform success rates, and coarse platform-specific failures. Direct
binary downloads are measurable through intent only; shell installs can be joined
through first launch. Browser privacy opt-outs and un-attributed/manual installs
are intentionally excluded from the joined funnel. Every conversion-bearing
event is also written to the dedicated
`jcode_install_firehose` Analytics Engine dataset before D1, so the 90-day
funnel is reconstructable during a D1 outage.

### Token subscription plan events (migration 0016)

All require `account_id`; `tier` and `model` are attached where relevant
(`model` is stored in the existing generic `model_start` column).

- `subscription_login`: `account_id`, `tier`
- `subscription_activated`: `account_id`, `tier`
- `subscription_budget_exhausted`: `account_id`, `tier`, `model`
- `subscription_router_error`: `account_id`, `tier`, `model`
- `account_linked`: `telemetry_id` (the standard `id` field) + `account_id`.
  This is the analytics<->account join anchor: it ties an anonymous CLI
  `telemetry_id` to a subscription `account_id`, and is never pruned.

Web + subscription events are firehosed to the separate `jcode_web_firehose`
dataset (`FIREHOSE_WEB_SCHEMA` in `src/worker.js`, also append-only): the
main `FIREHOSE_SCHEMA` is at Analytics Engine's 20-blob/20-double capacity.
For web events `index1` is the `visitor_id`.
The 0018 fields were appended without reordering: `blob18=metric_name`,
`blob19=rating`, `blob20=error_kind`, and `double2=metric_value`.

## Querying Data

```bash
# Where are our users? (country only; see migration 0022 and TELEMETRY.md)
npm run geo   # or: wrangler d1 execute jcode-telemetry --remote --file=geo.sql

# Users by country over the last 30 days, straight from the rollup
wrangler d1 execute jcode-telemetry --remote --command "SELECT COALESCE(last_country, 'unknown') AS country, COUNT(DISTINCT telemetry_id) AS users FROM daily_active_users WHERE activity_date >= date('now', '-30 days') AND last_is_ci = 0 GROUP BY 1 ORDER BY users DESC LIMIT 25"

# Total installs (raw, and excluding CI runners which mint a fresh id per job)
wrangler d1 execute jcode-telemetry --command "SELECT COUNT(DISTINCT telemetry_id) AS raw_installs, COUNT(DISTINCT CASE WHEN is_ci = 0 THEN telemetry_id END) AS installs_noci FROM events WHERE event = 'install'"

# Web vitals by route and rating over the retained 30-day D1 window
wrangler d1 execute jcode-telemetry --command "SELECT w.path, w.metric_name, w.rating, COUNT(*) AS samples, AVG(w.metric_value) AS avg_value FROM events e JOIN web_details w USING (event_id) WHERE e.event = 'web_vital' AND e.created_at > datetime('now', '-30 days') GROUP BY 1, 2, 3 ORDER BY 1, 2, 3"

# Classified web errors by route over the retained 90-day D1 window
wrangler d1 execute jcode-telemetry --command "SELECT w.path, w.error_kind, COUNT(*) AS errors FROM events e JOIN web_details w USING (event_id) WHERE e.event = 'web_error' AND e.created_at > datetime('now', '-90 days') GROUP BY 1, 2 ORDER BY errors DESC"

# Analytics Engine web-vital sample counts (append-only positions from 0018)
curl -s "https://api.cloudflare.com/client/v4/accounts/<ACCOUNT_ID>/analytics_engine/sql" \
  -H "Authorization: Bearer $CF_ANALYTICS_TOKEN" \
  -d "SELECT blob18 AS metric_name, blob19 AS rating, SUM(_sample_interval) AS samples, AVG(double2) AS avg_value FROM jcode_web_firehose WHERE blob1 = 'web_vital' AND timestamp > NOW() - INTERVAL '7' DAY GROUP BY metric_name, rating ORDER BY metric_name, rating"

# Weekly / monthly active users (canonical: use the rollup so every window
# shares one "meaningful" definition and includes session_crash + turn_end days).
# meaningful_release_*_noci is the headline product metric: real users on the
# release channel, excluding automated CI traffic (ephemeral runners that mint a
# fresh telemetry_id per job and otherwise inflate users/installs and tank retention).
# WAU (last 7 UTC days):
wrangler d1 execute jcode-telemetry --command "SELECT COUNT(DISTINCT telemetry_id) AS raw_wau, COUNT(DISTINCT CASE WHEN meaningful_active > 0 THEN telemetry_id END) AS meaningful_wau, COUNT(DISTINCT CASE WHEN meaningful_release_active > 0 THEN telemetry_id END) AS meaningful_release_wau, COUNT(DISTINCT CASE WHEN meaningful_release_active > 0 AND last_is_ci = 0 THEN telemetry_id END) AS meaningful_release_wau_noci FROM daily_active_users WHERE activity_date > date('now', '-7 days')"

# MAU (last 30 UTC days):
wrangler d1 execute jcode-telemetry --command "SELECT COUNT(DISTINCT telemetry_id) AS raw_mau, COUNT(DISTINCT CASE WHEN meaningful_active > 0 THEN telemetry_id END) AS meaningful_mau, COUNT(DISTINCT CASE WHEN meaningful_release_active > 0 THEN telemetry_id END) AS meaningful_release_mau, COUNT(DISTINCT CASE WHEN meaningful_release_active > 0 AND last_is_ci = 0 THEN telemetry_id END) AS meaningful_release_mau_noci FROM daily_active_users WHERE activity_date > date('now', '-30 days')"

# Raw vs meaningful active users this week, directly from raw events (matches the
# rollup definition: counts session_end/session_crash AND turn_end activity).
wrangler d1 execute jcode-telemetry --command "SELECT COUNT(DISTINCT telemetry_id) AS raw_wau, COUNT(DISTINCT CASE WHEN (event IN ('session_end','session_crash') AND (turns > 0 OR had_user_prompt > 0 OR had_assistant_response > 0 OR assistant_responses > 0 OR tool_calls > 0 OR executed_tool_calls > 0 OR duration_secs > 0 OR error_provider_timeout > 0 OR error_auth_failed > 0 OR error_tool_error > 0 OR error_mcp_error > 0 OR error_rate_limited > 0 OR provider_switches > 0 OR model_switches > 0)) OR (event = 'turn_end' AND (assistant_responses > 0 OR tool_calls > 0 OR executed_tool_calls > 0 OR file_write_calls > 0 OR tests_run > 0 OR turn_success > 0)) THEN telemetry_id END) AS meaningful_wau FROM events WHERE event IN ('session_end','session_crash','turn_end') AND created_at > datetime('now', '-7 days')"

# Provider distribution for meaningful sessions
wrangler d1 execute jcode-telemetry --command "SELECT provider_end, COUNT(*) as sessions FROM events WHERE event = 'session_end' AND (turns > 0 OR duration_mins > 0 OR error_provider_timeout > 0 OR error_auth_failed > 0 OR error_tool_error > 0 OR error_mcp_error > 0 OR error_rate_limited > 0 OR provider_switches > 0 OR model_switches > 0) GROUP BY provider_end ORDER BY sessions DESC"

# Average meaningful session duration
wrangler d1 execute jcode-telemetry --command "SELECT AVG(duration_mins) as avg_mins, AVG(turns) as avg_turns FROM events WHERE event = 'session_end' AND (turns > 0 OR duration_mins > 0 OR error_provider_timeout > 0 OR error_auth_failed > 0 OR error_tool_error > 0 OR error_mcp_error > 0 OR error_rate_limited > 0 OR provider_switches > 0 OR model_switches > 0)"

# Error rates. Count affected sessions/users, not raw sums: raw sums are
# dominated by runaway retry loops (one pre-breaker session logged 18k+ auth
# failures), which makes one broken install look like a fleet-wide outage.
wrangler d1 execute jcode-telemetry --command "SELECT COUNT(CASE WHEN error_provider_timeout > 0 THEN 1 END) as timeout_sessions, COUNT(CASE WHEN error_rate_limited > 0 THEN 1 END) as rate_limited_sessions, COUNT(CASE WHEN error_auth_failed > 0 THEN 1 END) as auth_failed_sessions, COUNT(DISTINCT CASE WHEN error_auth_failed > 0 THEN telemetry_id END) as auth_failed_users FROM events WHERE event = 'session_end'"

# Auth failure reasons (requires 0015; reasons recorded from explicit auth_failed onboarding steps)
wrangler d1 execute jcode-telemetry --command "SELECT auth_provider, auth_failure_reason, COUNT(*) AS n, COUNT(DISTINCT telemetry_id) AS users FROM events WHERE event = 'onboarding_step' AND step = 'auth_failed' AND created_at > datetime('now', '-30 days') GROUP BY 1, 2 ORDER BY n DESC"

# Version adoption
wrangler d1 execute jcode-telemetry --command "SELECT version, COUNT(DISTINCT telemetry_id) as users FROM events GROUP BY version ORDER BY version DESC"

# Heavy telemetry IDs (useful for spotting dev/test noise)
wrangler d1 execute jcode-telemetry --command "SELECT telemetry_id, COUNT(*) AS session_ends FROM events WHERE event = 'session_end' GROUP BY telemetry_id ORDER BY session_ends DESC LIMIT 20"

# OS/arch breakdown
wrangler d1 execute jcode-telemetry --command "SELECT os, arch, COUNT(DISTINCT telemetry_id) as users FROM events GROUP BY os, arch ORDER BY users DESC"

# Transport breakdown (requires 0002 transport migration)
wrangler d1 execute jcode-telemetry --command "SELECT SUM(transport_https) AS https, SUM(transport_persistent_ws_fresh) AS ws_fresh, SUM(transport_persistent_ws_reuse) AS ws_reuse, SUM(transport_cli_subprocess) AS cli, SUM(transport_native_http2) AS native_http2, SUM(transport_other) AS other FROM events WHERE event IN ('session_end', 'session_crash')"

# Telemetry health dashboard
wrangler d1 execute jcode-telemetry --file=health.sql

# Daily active users. Prefer meaningful_release_* as the headline product metric.
npm run dau

# Fast UTC-day DAU from the ingest-time rollup table
wrangler d1 execute jcode-telemetry --remote --command "SELECT COUNT(*) AS raw_today, SUM(CASE WHEN meaningful_active > 0 THEN 1 ELSE 0 END) AS meaningful_today, SUM(CASE WHEN release_active > 0 THEN 1 ELSE 0 END) AS raw_release_today, SUM(CASE WHEN meaningful_release_active > 0 THEN 1 ELSE 0 END) AS meaningful_release_today FROM daily_active_users WHERE activity_date = date('now')"

# Auth activation funnel by provider
wrangler d1 execute jcode-telemetry --command "SELECT auth_provider, COUNT(DISTINCT telemetry_id) AS users FROM events WHERE event = 'auth_success' GROUP BY auth_provider ORDER BY users DESC"

# Onboarding funnel steps
wrangler d1 execute jcode-telemetry --command "SELECT step, COUNT(DISTINCT telemetry_id) AS users FROM events WHERE event = 'onboarding_step' GROUP BY step ORDER BY users DESC"

# Recent explicit feedback
wrangler d1 execute jcode-telemetry --command "SELECT created_at, feedback_text, feedback_rating, feedback_reason, version, build_channel FROM events WHERE event = 'feedback' ORDER BY created_at DESC LIMIT 50"

# Session starts by UTC hour (workflow timing)
wrangler d1 execute jcode-telemetry --command "SELECT session_start_hour_utc, COUNT(*) AS sessions FROM events WHERE event = 'session_start' GROUP BY session_start_hour_utc ORDER BY session_start_hour_utc"

# Reliable concurrency with coverage (legacy lifecycle counters are untrusted)
npm run concurrency

# Per-turn latency and success
wrangler d1 execute jcode-telemetry --command "SELECT AVG(turn_active_duration_ms) AS avg_turn_ms, AVG(CASE WHEN turn_success > 0 THEN 1.0 ELSE 0.0 END) AS turn_success_rate FROM events WHERE event = 'turn_end' AND created_at > datetime('now', '-30 days')"

# Build-channel cleanup for active users
wrangler d1 execute jcode-telemetry --command "SELECT build_channel, COUNT(DISTINCT telemetry_id) AS users FROM events WHERE event IN ('session_end', 'session_crash') AND created_at > datetime('now', '-30 days') GROUP BY build_channel ORDER BY users DESC"

# D7 retention for users who installed 8-14 days ago
wrangler d1 execute jcode-telemetry --command "WITH cohort AS (SELECT DISTINCT telemetry_id FROM events WHERE event = 'install' AND created_at >= datetime('now', '-14 days') AND created_at < datetime('now', '-7 days')), retained AS (SELECT DISTINCT telemetry_id FROM events WHERE event IN ('session_end', 'session_crash') AND created_at >= datetime('now', '-7 days')) SELECT COUNT(*) AS cohort_users, (SELECT COUNT(*) FROM cohort WHERE telemetry_id IN retained) AS retained_users FROM cohort"

# Feature adoption (last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT SUM(feature_memory_used) AS memory_sessions, SUM(feature_swarm_used) AS swarm_sessions, SUM(feature_web_used) AS web_sessions, SUM(feature_email_used) AS email_sessions, SUM(feature_mcp_used) AS mcp_sessions, SUM(feature_side_panel_used) AS side_panel_sessions, SUM(feature_goal_used) AS goal_sessions, SUM(feature_selfdev_used) AS selfdev_sessions, SUM(feature_background_used) AS background_sessions, SUM(feature_subagent_used) AS subagent_sessions FROM events WHERE event IN ('session_end', 'session_crash') AND created_at > datetime('now', '-30 days')"

# Session success rate + abandonment rate (last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT AVG(CASE WHEN session_success > 0 THEN 1.0 ELSE 0.0 END) AS success_rate, AVG(CASE WHEN abandoned_before_response > 0 THEN 1.0 ELSE 0.0 END) AS abandoned_before_response_rate FROM events WHERE event IN ('session_end', 'session_crash') AND created_at > datetime('now', '-30 days')"

# Tool and response latency (last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT AVG(first_assistant_response_ms) AS avg_first_response_ms, AVG(first_tool_success_ms) AS avg_first_tool_success_ms, AVG(CASE WHEN executed_tool_calls > 0 THEN CAST(tool_latency_total_ms AS REAL) / executed_tool_calls END) AS avg_tool_latency_ms FROM events WHERE event IN ('session_end', 'session_crash') AND created_at > datetime('now', '-30 days')"

# --- Website + subscription analytics (requires 0016) ---

# Daily web visitors (distinct anonymous visitor_ids per UTC day, last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT date(e.created_at) AS day, COUNT(DISTINCT w.visitor_id) AS visitors, COUNT(*) AS pageviews FROM events e JOIN web_details w ON w.event_id = e.event_id WHERE e.event = 'web_pageview' AND e.created_at > datetime('now', '-30 days') GROUP BY day ORDER BY day"

# Pricing-page funnel: pageview -> CTA click by tier (last 30d).
# cta encodes the tier (plus_early_access / flagship_early_access / install).
wrangler d1 execute jcode-telemetry --command "WITH viewers AS (SELECT COUNT(DISTINCT w.visitor_id) AS n FROM events e JOIN web_details w ON w.event_id = e.event_id WHERE e.event = 'web_pageview' AND w.path = '/pricing' AND e.created_at > datetime('now', '-30 days')) SELECT w.cta, COUNT(DISTINCT w.visitor_id) AS clickers, (SELECT n FROM viewers) AS pricing_viewers, ROUND(1.0 * COUNT(DISTINCT w.visitor_id) / MAX(1, (SELECT n FROM viewers)), 4) AS click_through FROM events e JOIN web_details w ON w.event_id = e.event_id WHERE e.event = 'web_cta_click' AND w.path = '/pricing' AND e.created_at > datetime('now', '-30 days') GROUP BY w.cta ORDER BY clickers DESC"

# Traffic sources for pricing pageviews (last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT w.utm_source, w.utm_medium, w.utm_campaign, COUNT(DISTINCT w.visitor_id) AS visitors FROM events e JOIN web_details w ON w.event_id = e.event_id WHERE e.event = 'web_pageview' AND e.created_at > datetime('now', '-30 days') GROUP BY 1, 2, 3 ORDER BY visitors DESC"

# Subscription activations by tier (last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT tier, COUNT(DISTINCT account_id) AS accounts, COUNT(*) AS activations FROM events WHERE event = 'subscription_activated' AND created_at > datetime('now', '-30 days') GROUP BY tier ORDER BY accounts DESC"

# Budget exhaustion count (accounts hitting their token budget, by tier, last 30d)
wrangler d1 execute jcode-telemetry --command "SELECT tier, COUNT(*) AS exhaustion_events, COUNT(DISTINCT account_id) AS accounts FROM events WHERE event = 'subscription_budget_exhausted' AND created_at > datetime('now', '-30 days') GROUP BY tier ORDER BY exhaustion_events DESC"

# Subscription router errors by tier/model (last 7d)
wrangler d1 execute jcode-telemetry --command "SELECT tier, model_start AS model, COUNT(*) AS errors, COUNT(DISTINCT account_id) AS accounts FROM events WHERE event = 'subscription_router_error' AND created_at > datetime('now', '-7 days') GROUP BY 1, 2 ORDER BY errors DESC"

# account_linked join example: CLI usage (meaningful active days, last 30d)
# per subscribed account, via the telemetry_id <-> account_id anchor.
wrangler d1 execute jcode-telemetry --command "WITH links AS (SELECT DISTINCT telemetry_id, account_id FROM events WHERE event = 'account_linked') SELECT l.account_id, COUNT(DISTINCT d.activity_date) AS active_days_30d, SUM(d.turn_end_count) AS turns_30d FROM links l JOIN daily_active_users d ON d.telemetry_id = l.telemetry_id WHERE d.activity_date > date('now', '-30 days') AND d.meaningful_active > 0 GROUP BY l.account_id ORDER BY active_days_30d DESC LIMIT 50"
```

## What to watch for

- `session_start` far exceeding `session_end + session_crash` for multiple days
- `session_crash = 0` for long periods despite known crashes
- large `lifecycle_ids_without_install` counts
- a single telemetry ID dominating session totals (dev/test skew)
- zeroed transport totals after transport-aware releases (missing migration)
- `daily_active_users` row counts diverging from raw distinct-user checks
- headline DAU including `build_channel != 'release'` or raw event counts instead of distinct users
- headline DAU/installs including CI traffic (`is_ci = 1`); prefer the `*_noci` columns. A spike in `ci_ids_30d` / `ci_install_ids` from `health.sql` means CI runners are inflating user and install counts.

## Accuracy notes

- DAU/WAU/MAU should be distinct `telemetry_id` counts, never event counts. Heavy users and long-running agents can emit thousands of `turn_end` events in a day.
- Use `meaningful_release_active` for headline product usage. It excludes local/dev/git-checkout traffic and open/close sessions with no meaningful lifecycle activity.
- For the cleanest headline numbers, prefer the `*_noci` columns, which additionally exclude `is_ci = 1` traffic. Ephemeral CI runners mint a fresh `telemetry_id` per job, so unfiltered they look like brand-new users and installs, inflating active-user/install counts and depressing retention. The client also skips the `install` event under CI, so historical CI installs (before that ships) are the main residual source; the rollup's `last_is_ci` flag lets dashboards filter the rest. Raw events stay tagged (not dropped) so CI crash/error signal is still queryable.
- Meaningful activity is derived from `session_end`/`session_crash` **and** `turn_end` events. A `turn_end` only fires after a real user turn completes, so counting it keeps the metric accurate for users whose `session_end` is lost (process killed, machine shutdown, dropped final flush, or a session still open at UTC midnight).
- **Retention pruning**: D1 hard-caps databases at 10 GB on Workers Paid (500 MB on Free). When the cap is hit, every insert fails with HTTP 500 and telemetry silently stops being recorded (this happened in June 2026; ~3 days of events were lost). The worker now runs hourly bounded retention (`scheduled` handler, see `RETENTION_DAYS` in `src/worker.js`) that prunes high-volume raw rows: `turn_end`/`session_start`/`onboarding_step` after 30 days, `upgrade` after 60, `auth_success` after 180, `session_end`/`session_crash` after 365, `web_pageview`/`subscription_router_error` after 90, `web_cta_click`/`subscription_budget_exhausted` after 365, `subscription_login` after 180. `install`, `feedback`, `subscription_activated`, and `account_linked` rows are never pruned.  Because of this, **historical user/DAU queries must read `daily_active_users`, not raw `events`** - the rollup is backfilled across full history (migration 0014) and maintained at insert time.
- **D1 100-column cap**: production `events` has 98 columns after migration 0016 and D1 refuses `ALTER TABLE ADD COLUMN` past 100 (`too many columns`). Migration 0005's per-turn/session-cadence columns never applied to production `events`; migration 0013 moved those fields into `turn_details`/`session_details`, and migration 0016 put the web beacon fields in `web_details` for the same reason. Do not add new columns to `events`; add them to the detail tables.
- Raw events remain the source of truth within their retention windows. The `daily_active_users` table is an ingest-time rollup for cheap dashboard queries and is the durable record beyond those windows.
- The worker uses `INSERT OR IGNORE` keyed by `event_id`; rollups and detail rows are updated only when the canonical raw event insert succeeds, so client retries do not inflate counts.
- Telemetry still undercounts users who opt out (`JCODE_NO_TELEMETRY`, `DO_NOT_TRACK`, `~/.jcode/no_telemetry`) or whose network blocks telemetry, and may overcount one person using multiple machines.
