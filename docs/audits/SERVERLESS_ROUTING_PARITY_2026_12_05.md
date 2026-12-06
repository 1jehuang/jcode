# Serverless routing parity audit

Audited December 5, 2026. The serverless BYOK provider is not the local
`MultiProvider` running remotely. It implements a separate credential-vault
transport. Sharing the failure classifier alone did not provide routing parity.

## Findings

| Function | Local router | Serverless before this change | Work in this change |
| --- | --- | --- | --- |
| Stable priority, healthy-account preference, rotation within a tier | AccountPool | Sequential numbered slots | Shared pure ordering used by local and runtime |
| Pool membership and explicit exclusions | Enforced | Every uploaded alternate tried | Credential-free local policy manifest |
| Metered API billing opt-in | API keys manual by default | Uploaded keys could be automatic fallbacks | Effective membership sent explicitly, defaults fail closed |
| Disabled same-provider failover | Respected | Ignored | Manifest carries the setting |
| Cached exhaustion and cooldown | Account-scoped | Not considered | Manifest eligibility and tenant runtime health |
| Identity across credential changes | Stable account keys | Slot number only | Stable identity plus atomic vault revision |
| Policy change without secret change | Immediately reflected locally | Cached grant could hide change | Policy included in grant cache fingerprint |
| Expired saved OAuth credentials | Guarded refresh | Only partial bootstrap refresh | Guarded Claude and OpenAI refresh before import |
| Missing legacy policy | Not applicable | Implicit permission from slots | Primary only, no inferred billing permission |

The table describes implementation intent, not a claim that production has been
upgraded. Validation and deployment must be reported separately.

## Remaining differences, not solved by shared ordering

- Local provider/model selection, explicit per-session account pins and manual
  hot-swapping are not fully represented by the serverless turn protocol.
- Local cross-provider failover includes model eligibility, context/tool support
  checks and user consent/countdown. Serverless same-provider vault rotation is
  not a substitute for that workflow.
- The serverless OpenAI transport uses Chat Completions, not the native Codex
  OAuth transport. Uploading an OAuth access token does not make those equivalent.
- Bootstrap refresh before credential import is not the native providers'
  per-request OAuth lifecycle. The runtime only receives access tokens and
  cannot yet refresh tenant OAuth during a long-running session by itself.
- The reduced BYOK transports do not have all native streaming, image, tool and
  model-catalog behavior. Transport parity needs separate acceptance tests.
- Runtime health learned remotely and local health caches need a clear
  synchronization contract, including reset expiry. Remote cooldown/sticky state
  is tenant-scoped and protected from late-success races, but remains in memory
  and is not session pinning or restart-persistent health.
- Unsupported providers are rejected instead of sending their credentials to
  the Anthropic transport. This is deliberately safer, not Gemini/OpenRouter
  feature parity.

## Safety and rollout

Never instantiate the local router in a shared process while it reads global
login state, environment variables or disk paths. The reusable boundary must
accept explicit tenant credentials and policy without changing global state.

The auth proxy stores credential and policy snapshots under one lock and returns
a revision with both policy and credential lookups. A runtime must reject a
revision mismatch rather than use a slot whose identity changed during import.
A legacy mutation revokes old policy. No manifest contains raw credentials.

A proxy restart loses its current in-memory vault. Production rollout must
preserve or deliberately reimport tenant credentials, drain turns, coordinate
other runtime users, and verify the capabilities of the actually running binary.
A successful local or hosted test is not proof of live deployment.

## Validation recorded during this audit

- Shared ordering and rotation: exhaustive small-rank assignments plus existing
  local AccountPool tests, 15 focused tests passed on hosted builds.
- Gateway and auth proxy: `justrust test -p jcode-serverless --lib`, 29 tests
  passed, including real HTTP manifest forwarding, authenticated metadata,
  tenant isolation, revision matching, legacy revocation and logout cleanup.
- `justrust clippy -p jcode-serverless --lib -- -D warnings` passed.
- Final integrated `justrust check -p jcode-app-core` passed and
  `justrust test -p jcode-app-core --lib serverless_` passed all 59 selected
  client/runtime tests. This includes the routing capability gate, bounded
  OAuth refresh concurrency, expired-upload filtering, five-minute default
  cooldown and unsupported-provider rejection.
- The five focused local cooldown snapshot tests passed on hosted builds.
- No production restart or credential-vault migration was performed for this
  audit. The mobile runtime readiness requirement remains a separate rollout
  acceptance gate, not something satisfied by committing capability constants.
