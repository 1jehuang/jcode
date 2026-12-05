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
- The reduced BYOK transports do not have all native streaming, image, tool and
  model-catalog behavior. Transport parity needs separate acceptance tests.
- Runtime health learned remotely and local health caches need a clear
  synchronization contract, including reset expiry and concurrent request rules.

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
