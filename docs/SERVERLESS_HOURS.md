# Serverless session-hour allowance

The gateway grants every authenticated user 50 free serverless session hours per
UTC calendar month. This is execution time, not an inference-token allowance.
Local sessions are unrestricted and never create a serverless usage ledger.

## What counts

Only an active gateway turn counts, including its model calls and tools. Idle
clients, connected execution workers, and time between turns do not count. Each
concurrently running session consumes its own wall time. All sessions belonging
to one authenticated tenant share the same monthly allowance.

The tenant store persists `serverless-usage/usage.json` under a cross-process
file lock. One-second prepaid reservations prevent concurrent turns and restarts
from overspending the allowance. Normal completion, errors, and cancellation
refund the unused portion. A crash can retain at most one prepaid second per
active turn. Recovery turns are metered too. UTC month rollover resets usage.

At exhaustion, the gateway stops the active turn and returns HTTP 402 with a
structured `serverless_hours_exhausted` response containing used, limit,
remaining seconds, the UTC reset timestamp, and an upgrade URL. The client
explains the limit, displays `https://jcode.sh/pricing`, and offers
`jcode --no-serverless` as an unrestricted local alternative. It does not
silently change runtime, purchase a plan, or send the failed turn again.

## Verified upgrades

An authenticated account-service `/v1/me` response can include:

```json
{"serverless": {"limit_seconds": 360000}}
```

During the next gateway auth exchange, this verified entitlement replaces the
stored allowance without resetting consumed time. Removing the field removes a
stale override, restoring the free default. The free 50-hour floor always
applies. Client tier strings and inference spending caps are never accepted as
runtime entitlements. The account service must publish this field for automatic
paid upgrades to take effect. A pricing link alone does not grant extra hours.

Operators can alternatively configure `JCODE_SERVERLESS_TENANT_HOURS` as a JSON
object mapping authenticated tenant IDs to hour limits of at least 50. These
operator defaults apply only when no explicit verified entitlement is stored.
Quota exhaustion invalidates the client's cached grant, so relaunching serverless
after upgrading performs a fresh account verification.

## Exact saved-account routes

Clients forward saved model/account pins through `TurnContext.route` and require
`exact_route.v1` in gateway health capabilities. The runtime resolves the saved
label against the tenant's fresh vault routing manifest and forwards the exact
upstream model. Missing, ambiguous, wrong-provider, and exhausted account pins
fail closed. They never silently select a different account. Older gateways
must be upgraded before accepting an exact-route client.

## Rolling deployment

Upgrade the auth proxy as well as the gateway. Exact routes require the proxy's
fresh routing-manifest endpoint, not just a gateway health capability. Reusing
an old proxy can pass the health check but fail before inference.

When starting a parallel gateway against shared tenant storage, set the trusted
process environment `JCODE_SERVERLESS_RECOVER_INFLIGHT=off`. This prevents the
new generation from replaying checkpoints still owned by the old generation.
Cold starts recover by default. Do not enable recovery on a shared rolling
generation until the old owner has drained and stale failed checkpoints have
been inspected. Never restart an active gateway solely to refresh its binary.

### December 8, 2026 gateway rollout (16:06 Pacific)

`runtime.jcode.sh` switched new Caddy connections to `ba4233477`, including
session telemetry schema `389486d04`. The candidate listened only on loopback.
It retained the previous gateway's health capabilities, recovered zero in-flight
turns, and passed the authenticated status check before cutover. The previous
service kept its PID and was left running for existing connections.

After cutover the public `/v1/admin/status` rejected anonymous access. The
same endpoint, authenticated, returned the exact candidate revision and a
`session_usage` array. The array was empty at acceptance, so optional fields
(`last_prompt`, `plan_title`, `runtime_version`, `client_version`) were not
observed in a live row. Status bodies and tenant content were not logged.

Rollback: `systemctl disable --now jcode-serverless-usageba4233477-switch` on
the gateway host restores the prior route for new connections. Leave both
gateway services running until their established connections have drained.
