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
