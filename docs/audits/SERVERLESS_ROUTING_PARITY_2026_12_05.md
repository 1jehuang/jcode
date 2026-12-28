# Serverless routing parity audit

Updated December 6, 2026. Serverless does not instantiate the host machine's
`MultiProvider`. It reuses the local policy and native wire implementations at
explicit tenant-safe boundaries. Deployment evidence is recorded separately
below. A successful build alone is not production acceptance.

## Implemented boundaries

| Function | Shared implementation and serverless behavior |
| --- | --- |
| Account ordering and rotation | The same pure priority, health, eligibility and rank-aware rotation policy as local AccountPool. |
| Billing permission | Explicit pool membership and API-key opt-in in a credential-free routing manifest. Legacy slots do not grant fallback consent. |
| Exact model/account selection | Session turn context carries the actual model and account API method. Identity is resolved against a fresh atomic vault revision, never a remembered slot number. |
| Cross-provider failover | Account-scoped model catalogs and the local consent/countdown workflow use shared eligibility. A remote error is not permission to silently change providers or billing accounts. |
| Native Anthropic | Explicit tenant credentials feed the existing Messages request builder, tools/images, OAuth headers and stream parser. No global login lookup, host usage cache, or host credential refresh. |
| Native OpenAI | Explicit tenant credentials feed the existing Responses request builder and SSE parser, including Codex OAuth endpoint and account identity. No Chat Completions approximation. |
| OAuth lifecycle | Exact-slot refresh metadata is uploaded by the local client. Auth proxy refresh locks, conditional forced refresh and stale-upload protection keep renewal tenant-scoped. The shared runtime never receives refresh tokens. |
| Grant lifecycle | Client clones serialize short-lived grant renewal, reject tenant/provider changes and avoid uploading stale credential snapshots on renewal. |
| Restart vault | Auth proxy versioned snapshots persist every tenant's credentials, OAuth rotations, policy and revision with mode-0600 atomic writes, a single-writer lock and fail-closed recovery. Legacy seeds are upgraded without dropping tenants. |
| Restart health | Tenant-scoped atomic snapshots persist account cooldowns and sticky identities, with expiry pruning and late-success protection. No credentials or grants are written to health snapshots. |
| Catalog behavior | Available routes retain real account-scoped model identities, including arbitrary future model names. Provider display names are not invented model IDs. |

## Safety contract

- Never fall back to process-global provider credentials when a tenant factory is
  absent. Native constructors must use only explicit credentials.
- Context-size and transport failures do not authorize account rotation. Native
  preflight errors must reach the router before exposing response events.
- Policy/slot revision races fail closed. A refresh of the same identity does not
  change policy revision. Logout cannot be undone by an in-flight refresh.
- Cross-provider changes retain the local model/context/tool eligibility and
  consent path. Manual selections are not automatic billing permission.
- Runtime cooldown state is distinct from local cached usage. The uploaded local
  deadline and remotely learned deadline are both enforced; expired deadlines
  cease blocking independently.
- Anthropic and OpenAI have tenant-native adapters. Other provider families must
  be rejected, not routed to a different provider's transport. This work does not
  claim native parity for unsupported Gemini/OpenRouter/etc. transports.

## Validation and deployment ledger

The December 5 baseline passed 15 shared-policy tests, five cooldown tests,
29 gateway/proxy tests and 59 app-core serverless tests. It was not deployed
as part of that audit.

December 6 implementation validation recorded so far:

- Native Anthropic: seven tenant tests and full runtime suite, 130 passed,
  one ignored.
- Native OpenAI: tenant wire-isolation tests, including concurrent tenants,
  native factory registration and explicit credentials.
- Client lifecycle: nine focused tests for grant renewal, identity guards and
  exact-account metadata collection.
- Integrated client: 70 focused tests passed, including automatic/default versus
  strict manual routes, per-turn reasoning controls and per-turn worker reconnect.
- Durable auth proxy: 20 focused tests passed. The compiled release binary also
  passed a real two-tenant HTTP import, process restart, OAuth metadata/policy/
  revision recovery and mode-0600 file check in an isolated sandbox.
- Gateway: 36 focused tests passed, one existing ignored.
- Tenant routing health: seven focused tests passed, including restart roundtrip,
  tenant isolation, corrupt-state rejection and slot reorder safety.

Final integrated tests, immutable artifact identity, vault migration counts,
production switch and running-service acceptance remain to be appended after
they have actually completed. Existing production turns must not be restarted.

## Production rollout acceptance, 2026-12-06 04:55 UTC

The parity gateway and durable auth proxy are deployed. The production binary
was built from `3724c3fa6` (native policy/transport integration `95e652850`).
Client-only model-switch followup `81afa7c15` was subsequently tested, rebuilt,
and activated atomically in the local launcher, without restarting the daemon.
The standalone HTTPS acceptance example explicitly initializes Rustls, matching
the main binary's existing process-level initialization.

Immutable runtime archive SHA-256:
`3efa3d94ef04fa5a16d391d982fd6080f56657fcf38a6d3d85d5829c0ffcca38`.
Runtime binary SHA-256:
`a28957a9b00bc359fafac6a86979acbae785973fd6ee24ad91fc81bff4f34bb6`.
Proxy archive SHA-256:
`ebfdd20968c6aa1677af2ab6559d5ef6f53805b0ba8b66973aaa78df95beb9ec`.
Activated client binary SHA-256:
`318c31ffdf9a300be6c83fdc33f588e1a747ec23f280cdb886d6d5a455004002`.
Artifacts are pinned under `/opt/jcode-serverless/releases/parity-*`.

Acceptance evidence:

- Hosted integrated app-core serverless regression suite and authoritative
  fresh-session route-identity regression passed. Final gateway library suite
  passed, with its existing ignored test retained. Final native-specific tests
  included 48 runtime and 9 OpenAI tenant tests.
- Staged proxy `8792` and gateway `8793` preserved all **4 tenants and 12
  credential slots** from both legacy generations. Rollback generation was
  backfilled with missing legacy tenants, never overwriting its current tenant.
- Real staged Anthropic and OpenAI requests each returned exactly `PARITY_OK`,
  using uploaded account-scoped credentials, explicit model selection, attached
  reverse workers and private disposable workspaces.
- Before public cutover, both idle staged services were restarted. The private
  mode-0600 vault retained **4 tenants, 12 slots, 3 OAuth metadata entries**.
  A real Anthropic request passed again after restart. Original gateway PID
  `91234` remained unchanged. Recovery of legacy in-flight checkpoints remains
  explicitly disabled for the new generation to avoid replaying stale tools.
- New Caddy connections now go to `8793` via the narrow owner-scoped OUTPUT NAT
  rule installed by `jcode-serverless-parity-switch`. No Caddy reload, legacy
  gateway restart, auth-proxy restart, or daemon restart was performed. Existing
  legacy connections and active turns were left intact.
- Both providers then passed real inference round trips over the public HTTPS
  endpoint. Public health advertises `account_routing.v1`, `exact_route.v1`,
  `turn_context.v1`, `turns.cancel.v1`, and `turn_controls.v1`.
- Mobile readiness returned `compatible: true`, `companion_compatible: true`,
  and an empty missing-capabilities list. This protocol check is supplemental
  to, not a substitute for, the two real public inference requests above.

Rollback new traffic with `systemctl stop jcode-serverless-parity-switch`.
Do not stop a generation with active turns. Persistent vault state is at
`/var/lib/jcode-serverless-parity/vault.json`. Admin `active_workers` snapshots
in this revision are cumulative, not a reliable live-socket liveness check.
Restart acceptance checked zero active turns and zero established gateway TCP
sockets instead.

This rollout supplies native Anthropic/OpenAI routing, same-provider consented
account failover, strict manual pins, reasoning controls, OAuth renewal, and
restart-safe tenant state. It does not claim native transport parity for every
other local provider. Unsupported provider requests still fail explicitly.

## Generation 20261208, 2026-12-08 23:19 UTC

Production was still serving the 2026-12-06 build from `3724c3fa6`, so clients
saw the pre-`835999a37` catch-all `exact route account unavailable` error.
New generation built from `157530238` (includes `835999a37`), runtime binary
SHA-256 `bd28044388043c1bfb6615994f55f91df7213eb4d5b5e4b79b0f33b472b69903`,
installed at `/opt/jcode-serverless/releases/parity-runtime-bin-<sha>` with the
previous bundled loader and libraries. It runs as
`jcode-serverless-gen20261208.service` on `127.0.0.1:8794` against the same
parity auth proxy `8792` and vault. `jcode-serverless-gen20261208-switch`
redirects only new Caddy connections. The 8793 generation and its existing
connections were left running. Real public `PARITY_OK` round trips passed for
OpenAI and Anthropic after the switch.

Rollback new traffic with `systemctl stop jcode-serverless-gen20261208-switch`.

## Provider-scoped grants, 2026-12-17 18:47 UTC

The gateway was already serving `29fff2f8f`, which contains the grant and
framing fixes. Its separate auth proxy still used the December 6 archive.
The proxy now runs the locked release built from `da73281de`. The SHA-256 of
the executable serving the private listener matched the staged binary:
`1f2974cfbd6272fc995dcf5e89854e890292306ceaa8793fd005aead4cdd7475`.

The handoff took 375 ms. The old writer first finished its requests and
released the vault lock. The new process acquired the same lock. Both
dependent gateway processes kept their PIDs. A queued request without a grant
returned the expected 403. The temporary queue drained and its route was
removed. Authenticated status confirmed the gateway was not draining, and
public health returned 200 with all 22 capabilities.

The forward and rollback rehearsals used isolated fixtures. Each preserved
the dependent process and completed four queued requests. All 31 auth-proxy
tests passed after deployment. Provider mismatch and refresh behavior were
tested with synthetic tenants, not customer credentials.
