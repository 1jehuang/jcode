# Shared hosted runtime isolation: proof ledger

**Claim under review:** for an authenticated tenant A, adding any other tenants'
requests does not change A's private state or returned data, given identical A
inputs, public configuration and external outcomes. Deliberate operator access,
shared capacity, scheduling, timing, outages and resource exhaustion are outside
this data-isolation claim. This is not a whole-program proof.

## Reproduce from the repository root

```sh
python3 -B verification/hosted/form/verify.py  # primary workspace specification
python3 verification/kani/hosted.py  # Kani 0.68.0, see ../README.md
uv run --no-project --with z3-solver==4.13.4.0 python verification/hosted/induction.py
uv run --no-project --with z3-solver==4.13.4.0 python verification/hosted/workspace.py
verification/tla/run.sh
cargo test --locked -p jcode-serverless --lib -- --test-threads=1
cargo test --locked -p jcode-app-core --lib -- serverless tool::remote_exec::mobile_device tool::remote_exec::sandbox --test-threads=1
cargo test --locked -p jcode-base --lib -- serverless_external_store serverless_wait_ignores_foreign_progress
```

The formal workflow checks the native Form contract before running Kani,
Z3, TLC and the serverless library tests. Linux CI also runs the app-core
cohort and the focused workspace gate.
Kani records logs per harness and requires an explicit success for each
expected name. The runner tests independently enumerate the required fault
controls. TLC requires the expected outcomes for every checked-in configuration.
The SMT script rejects unknowns, timeouts, duplicates and missing obligations.

## Owner laptops and GitHub

**Safety claim:** the owner route is usable only on the expressly selected
live connection of the current verified tenant and turn. A mobile Git grant
is usable only on its own private sandbox channel at issue, then by the same
account's guest while that exact command and original turn are authorized.
The guest receives a temporary ticket, not the GitHub token. These are checks
at authorization time, not a promise to undo already accepted work.

**Start with [native Form](form/README.md).** One gate specification supplies
Kani's expected decisions and the shared binding and Git predicates for the
Z3 and TLA+ models. Form proves tenant projection for arbitrary finite write
histories and checks that neither an old laptop selection nor an upload can
survive a change to its pinned turn or resource. The independent backend
checks still cover Rust representations, flat registry layouts and ordering.
The older Lean-based Form examples below concern different contracts.

The normal Linux CI job checks Form and all generated bindings, then runs
`python3 verification/kani/hosted.py --workspace-only`,
the pinned TLC suite, the [Z3 registry proof](workspace.md), and the actual
Rust fixture paths. The existing dispatch policy is unchanged. Run the same
checks on the exact candidate before rolling a gateway. A passing run on an
older commit or a distinct deployment branch is not a release check.

| Production boundary | Checked behavior |
| --- | --- |
| `mobile_http.rs`, `turns.rs`, `mobile_device.rs` | A verified remote identity must match the signed tenant before preparing a workspace or registering a laptop. Missing, local or mismatched identity fails. |
| `mobile_http/renewal.rs`, `workspace_access.rs` | Only the live executor can renew the turn's computer lease. A matching recheck must complete before expiry. The next deadline is a checked hour from confirmation, not added to the old deadline. This does not renew Git, handoff or the device socket. |
| `remote_exec/{sandbox,mobile_device}.rs`, `mobile_device/scope.rs` | The permit includes environment permission, tenant, session, live request identity, scope and both lease lifetimes. The selected connection is pinned, not resolved again by name. The device checks the scoped frame locally. |
| `serverless_runtime/sandbox/ssh.rs`, `gateway/github.rs` | Verified guest metadata belongs to the socket, not the caller. The tenant and scoped session must match. The Git envelope is bound only after authenticated session preparation. |
| `gateway/github/http.rs` | Only the local ingress attests the guest's dedicated IPv4. The second authorization after upload rechecks membership, registration pointer, source and lifetime. Retaining an upload cannot keep a registration alive. |

Kani imports the real `workspace_access.rs` predicates. The account harness uses
independent valid 1..4-byte names or `local`, including a missing verifier
result. Turn and guest comparisons use the four representative labels below
and a local turn. Booleans, 64-bit time/deadline pairs, IPv4 and IPv6 socket
peers and optional IPv4 observations are symbolic over their full domains.
The assertions also require the permitted cases. The focused runner checks
seven harnesses including the two original scope proofs. Eighteen temporary
source mutations must each refute the intended assertion. The [two lifecycle
models](../tla/README.md) separately check revocation order, interleaved
same-name tenants and nonvacuous completions. Neither is a compiler proof
that all paths through the runtime refine the model.

The model starts with an authenticated binding. Pairing the phone receipt
with a live computer message in `github/delivery.rs` is an upstream adapter,
not a theorem about receipt delivery or the pairing timeout.

The renewal predicate checks 64-bit addition, strict expiry and verified
owner equality. Clock sampling, task cancellation, account API outcomes and
atomic publication are tested adapters, not conclusions of the proof.
The Rust tests use two simultaneous accounts, a warm sandbox and a laptop,
loopback Git with synthetic OAuth and fine-grained tokens, and an upload
paused across retirement and replacement of the same ID. They test redaction
and routing, not all possible information flows. Assume correct account and
clock inputs, private authenticated worker channels, accurate liveness and
fresh ticket IDs. The [deployment contract](../../docs/SERVERLESS.md#opt-in-github-on-mobile)
requires trustworthy ingress and exclusive egress per active **account**.
An address is corroboration, not a principal. Same-account code can share a
guest. Authorized laptop tools run with the OS user's authority. No proof of
GitHub's permission enforcement, TLS, OAuth, the phone's Keychain, host or
guest OS isolation, or arbitrary user code is claimed.

## What is checked

* **Partition model.** Z3 checks the base and step obligations for equality
  between a tenant's solo state and its projection from an arbitrary shared
  map. Its own event must give the same response and next state. A foreign
  event must leave the projection unchanged. Induction extends these steps
  to any finite trace and any number of principals. This assumes each event
  reads and updates only its authenticated partition. Fault controls mix
  inputs, outputs or destinations and require a witness of interference.
* **Keys.** Z3 proves injectivity of `tenant::session`, `tenant/resource`
  and `tenant:resource` for delimiter-free tenant prefixes and arbitrary
  suffixes. Unequal lengths force a separator inside the longer prefix.
  Equal lengths allow direct cancellation. Each unrestricted-prefix control
  must admit a collision. The slash proof concerns strings, not inodes.
* **Production policy.** `verification/kani/isolation.rs` directly imports
  `crates/jcode-serverless/src/isolation.rs`. Symbolic byte slices of lengths
  0 through 129 cover the entire accepted range and first rejected length.
  The checks cover the component alphabet and reserved remote name `local`.
  Owner checks and vault/turn tuple equality use representatives `a`, `aa`,
  `b`, `a-b`, not arbitrary strings. Worker key parts are checked for exact
  slice identity on distinct repeated-character inputs of all lengths 1..128.
  Standard-library concatenation is trusted and exercised natively for all
  16,384 length pairs and an equal-label case. This is not a proof of the
  allocator or byte copies.
* **Device grants.** Kani imports `gateway/mobile_device/scope.rs` and parses
  `session_exec-a`, `*` and `@owner-v1`. Turn owner and tenant vary independently
  over all valid 1..4-byte names plus `local`, both direct-mobile flags and six
  session examples. Frame checks use that owner domain and the 12 literal keys
  in `hosted_device_frames_are_scoped` (unwind 24 for both proofs). The runner
  requires counterexamples when either owner check is weakened, `*` accepts
  non-direct turns, or legacy grants accept an owner route. Native tests cover
  every ASCII byte and all tenant/session length pairs 0..129 on fixed patterns.
  The workspace proofs above cover the decision on supplied identity, expiry
  and liveness inputs. Their provenance and correct invocation at dispatch
  still require the adapter and integration checks.
* **Workspace dispatch.** The production `remote_exec/policy.rs` selector is
  checked over all 24 combinations of scope, required-worker flag, worker mode
  and registration kind. Scoped or required sessions can select only a reverse
  attachment or an offline result, never a default pool, command or host.
  The `::` classification check covers eight-byte inputs from the allowed
  alphabet with and without a separator at every interior position. Native
  tests use the real encoder at all 16,384 supported length pairs and exercise
  first use, attachment, stale pooled clients, two owners and disconnection.
  This proof applies to the six routed built-ins, not every tool or local
  hook. SDK overlay installation uses the same reserved namespace predicate.
  Native tests reject workspace callback overrides and prompt overlays for
  hosted sessions and swarm aliases, with a positive unscoped SDK control.
  Swarm worker dispatch is handled separately by its parent binding.
* **Background tasks.** Kani checks exact session and task matching on the
  representative labels above and the accepted single-byte ID alphabet. The
  hosted `bg` tool checks explicit and implicit selection, including every ID
  in a multi-wait, before action dispatch. Global cleanup is unavailable to
  hosted callers. Session-owned discovery checks status records before task
  reconciliation. Native tests cover two owners, mixed selections, output,
  cancellation, delivery aliases and foreign progress events with the same ID.
  The manager assumes trusted task files and stable ownership between selection
  and use. Hosted spawned/adopted IDs include a random UUID to avoid reuse.
  This is not a proof of filesystem integrity or all internal manager callers.
* **Live tool calls.** The global in-flight map keys registrations and RAII
  release by `(scoped session, provider call ID)`. Kani checks actual key
  equality for the representative strings above. Native tests reuse provider
  IDs across sessions and check independent release, repair and hibernation.
* **Rolling handoff.** Kani checks the production `handoff` decision for all
  48 combinations of owner agreement, expiry, turn agreement, missing/wrong/right
  receipt and request agreement. Only a matching owner can discard expired state
  or redeem a receipt. The actual comparisons and filesystem operations are not
  part of that Boolean proof. Native tests copy foreign pending state between
  stores, check rejection including expiry, and check single-use consumption.
* **Concurrency models.** `HostedIsolation.tla` explores 144 states for two
  owners sharing a session name, worker attach, start, crash, recovery and
  completion. Dropping worker scope or accepting foreign recovery must fail.
  `TurnIsolation.tla` explores 196 states and requires two further failure
  witnesses. See [turn replay](../tla/README.md) for the 100,000 real Rust
  registry traces, bounds and omitted races.

## Implementation evidence and open obligations

| Boundary | Enforcement / tests | What is still trusted or unproved |
|---|---|---|
| Login and grants | Validated `RemoteId` including serde. Hosted context derives identity from its private store and issues its grant from the same identity. | Correct account authority, signature security, expiry and operator authorization. |
| Vault and provider | Scoped vault and OAuth keys, concurrent import, restart, rotation, BYOK and auth-proxy tests. | All external provider effects, temporary credentials, logging and cache behavior. |
| Sessions and recovery | Context ownership checks before execution and persistence. Unix scoped file operations pin directories, reject symlinks and check link count before truncating. | Service-owned case-sensitive filesystem, trusted base and host, no hostile mount or rename authority. `resolve` alone is lexical. Raw operator telemetry paths and non-Unix I/O are outside the descriptor checks. |
| [Hosted session search](#hosted-session-search) | A native turn binds a tenant store and a session. Every scan checks the exact execution key. No ambient search fallback. | Correct login and store assignment, the filesystem assumptions above and the projection from stored turns to search results. |
| Worker and tool dispatch | Tenant/session keys on attach and dispatch, native concurrent reverse-worker tests and swarm recovery tests. | All task-local propagation, process globals, tool effects, async interleavings and remote worker implementations. |

The [auth proxy test](../../crates/jcode-serverless/src/auth_proxy/credential_tests.rs)
uses two tenants with distinct credentials in the same slots. For both reads
and refreshes, it checks that each `anthropic` grant returns its tenant's
primary or `anthropic#2` credential. It checks **403** for OpenAI slots,
malformed slots, duplicate grant or provider headers, and an `anthropic#2`
grant requesting the primary. The absent `anthropic#3` returns **404**.
This is a native HTTP regression test, not a proof of isolation or a test of
live OAuth rotation.

Gateway root agents and swarm children opt out of the host session save path.
The flag is not serialized. It is set again after verifying a handoff, before
constructing the agent. A temporary-home regression exercises ordinary, forced,
cloned and restored saves and checks that local saves still work. This does not
cover independent tool-managed storage or external telemetry.

On Unix, hosted handoff receipts, swarm journals, routing snapshots and usage
accounting now share descriptor-relative locks or atomic snapshot operations.
Onboarding mutations enumerate sessions via a pinned directory, bound ledger
reads to 512 KiB and replace snapshots under the authenticated store lock.
Account exchange rejects local identities and uses the same tenant store for
cosmetic account metadata. Tests cover linked directories and ledgers, oversized
input and a verifier returning a local identity. Operator-only snapshot reads
remain separate from the mutation path.
Worker markers use scoped I/O and storage failures abort attachment or dispatch.
The accounting override key comes from the store identity rather than parsing a
path. Native tests reject linked directories during snapshot replacement, locking,
receipt removal and quota changes. These are implementation checks, not a proof
of POSIX behavior, fsync crash durability or all async interleavings.

The missing refinement argument is that **every** reachable hosted side effect
and every observable response uses only the authenticated partition or approved
public inputs. The SMT transition cannot establish this by itself. Closing it
requires an inventory of effects, restricting ambient capabilities and verifying
those adapters and their composition, including reload and async callbacks.
Do not use passing CI as certification of the deployed service.

### Hosted session search

For a fixed query and unchanged account history, changing another account's
history or the gateway's local files must not change the report, including
counts, ordering and context. The boundary is the authenticated **account**.
The current session identifies the caller, not the only chat it may search.

* [Search.form](form/Search.form) proves that an allowed scope requires a
  binding and both identities to match. A report over the owner's projected
  row agrees with a solo run. The proof assumes the report reads only that
  row. It does not prove the Rust implementation makes those reads.
* [Reader tests](../../crates/jcode-serverless/src/gateway/session_search/tests.rs)
  check execution keys, projection, limits and linked or replaced files.
  [Runtime tests](../../crates/jcode-app-core/src/serverless_runtime/session_search_tests.rs)
  compare complete nested tool receipts before and after foreign writes, and
  require two simultaneous authenticated accounts using identical session IDs
  to receive their own answer and surrounding prompt, never their peer's.
* Run the [release canary](../../docs/SERVERLESS.md#verify-the-turn-not-just-the-listener)
  on the exact binary before rollout. It requires a positive owner hit and
  rejects foreign, host-local and external markers in the tool response.
  A tool that always returns no results fails this check too.

### Vault insert refinement

`induction.py` separately models `TenantSecretVault::insert` with flat tuple-keyed
secret and OAuth maps and tenant-keyed routing and revision maps. For an arbitrary
observer and provider, a committed insert matches the solo update for its owner
and leaves every other projection unchanged. Failed persistence leaves the
in-memory projection unchanged. Iteration requires initially matching projections,
serialized updates and matching persistence outcomes for corresponding own calls.
The controls misdirect credentials or routing, or read another tenant's revision.
This is a manual transition model, not a Rust extraction. It does not show that
shared storage failures are independent, or cover disk effects, refresh or imports.

### Form proof of vault traces

Run from the Jcode root with form-lang at `07405895463be72f6bf681497982712f8ae1d988`:

```sh
proof="$PWD/verification/hosted/Vault.lean"
(cd "${FORM_LANG_DIR:-$HOME/form-lang}" && lake build FormLang.Refine &&
  lake env lean -DwarningAsError=true "$proof")
```

`trace` constructs a Form implementation from solo rows to a shared flat map.
It proves equality of the full selected row and read history for arbitrary finite
Form programs, including counted loops and branches on that tenant's view.
`two_runs` allows arbitrary other initial rows and different foreign actions
where replacing each foreign operation by skip yields identical programs.
It does not permit branching on another tenant's state. The action inputs are
already authenticated and reconciled. Only committed secret changes are modeled,
not OAuth metadata, validation, the Rust implementation or timing.

Unconditional reply equality under failures is **not** the right theorem for
the current shared vault. In `auth_proxy/persistence.rs`, failed rotation
persistence marks the entire vault dirty. With continued disk failure, `get`
for an unchanged tenant returns `None` on failed flush, whereas a clean vault
would serve its existing credential. `availability_differs` checks that contrast
and `returned_value` proves the modeled gate can withhold but not substitute a
value. This gate is separate from `trace`. Do not remove the fail-closed check.

### Form worker registry

Run `verification/hosted/check-form.sh` to check both Form models with the
checkout above. `Worker.lean` uses byte lists for `TenantId::session_key`.
With colon-free tenant IDs, decoding recovers both inputs even for arbitrary
session bytes. Every encoded key triggers scoped routing. `HostedWorker.trace`
proves that the selected tenant's slots and route history match an isolated
registry that only chooses attached or offline, independent of worker mode
and the required flag. This models `remote_exec/policy.rs` and atomic slot
updates, not stream identity, transport, swarm redirection or lock ordering.

### Rust contracts through Form

With JustRust signed in, Lean on PATH and the Form checkout above, run
`verification/hosted/check-form.sh`. In addition to the two manual models it
builds the serverless library and runs an explicit export test. The test compiles
`src/isolation.rs` as an independent Rust library on the hosted builder and
returns text MIR. This avoids a second implementation of the four policies.
`check-policy.py` invokes Form's `scripts/form-rust.py` on that fresh artifact,
then checks that removing tenant comparison and introducing an unknown operation
both fail. `Policy.lean.in` states the contracts independently of the MIR.

Normal returns only: ownership requires both IDs, credential and turn tuples are
injective, and session parts have the expected order and delimiter. The compiler,
MIR bridge, reference/string semantics, and correspondence of this standalone
module to the gateway build are trusted. The artifact is not extracted from a
deployed binary. No assertion about all Rust semantics, exceptional paths or
callers follows. See Form's `docs/RUST-SURFACE.md` for the coverage boundary.
