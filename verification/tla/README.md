# Session and hosted tenant safety in TLA+

The runner checks reload and pinned-account safety, [shared hosted turns](#shared-hosted-turn-registry),
and [owner device and GitHub command lifecycles](#owner-device-and-github-command-lifecycles).

`ReloadRecovery.tla` directly covers the observed bug: a **Local** session launched with
`--no-serverless` reloads without carrying that opt-out, and a serverless-enabled
startup default routes the replacement client to **Serverless**. It does not
model a remote-to-local provider escape or transcript/tool-stripping recovery.

```sh
./verification/tla/run.sh
# Optional: preserve full TLC output outside the checkout.
TLC_RESULTS_DIR="$HOME/tlc-results" ./verification/tla/run.sh
```

## Checked protocol

`ReloadRecovery.tla` begins with all four combinations of current runtime
(`Local`, `Serverless`) and startup default (off, on). Client binary version,
daemon binary version, and their bounded process generations are independent.

* `RequestReload` captures the re-exec routing argument before replacement.
  A corrected client explicitly supplies its **current** mode. The legacy old
  local client drops `--no-serverless`, represented as `unspecified`.
* `ExecNewClient` starts the **new** binary. Explicit routing wins. If the old
  process supplied no mode, the startup default wins, reproducing Local to
  Serverless even though the replacement binary is corrected.
* A corrected reload from an already-Serverless session **stays Serverless**.
  There is no automatic inference that this session used to be Local. This
  holds for either startup default, not just the default that caused the bug.
* `UserLocalRelaunch` is a separate explicit user stop/relaunch with
  `--no-serverless` into a corrected binary. It changes intended mode to Local.
  Ordinary reload never does that for a current Serverless session. It neither
  strips transcript tools nor removes saved accounts.
* Client/daemon crashes, version changes, restarts, reconnects, and delayed
  observations can interleave. Observations from stale process generations
  are ignored. Supervised crash restart is assumed to retain durable current
  mode. This assumption is not a claim that arbitrary shell restart arguments
  preserve mode or that crash-state filesystem writes are atomic in Rust.
* The expected saved account is `work`. Observed account can be `work`,
  `personal`, or missing. Availability is separate from account identity.
  In Local mode, turns require an available expected account and an exact
  expected/observed match. Unavailable or missing accounts block, rather than
  fail over. Account observation may change arbitrarily between turns, so the
  guard is checked again for every turn. The turn snapshot records its actual
  account and runtime, independent of later observations/relaunches.
* Serverless BYOK intentionally does **not** enforce local account labels,
  matching `session_policy::saved_account_mismatch`. `NoWrongAccountTurn` and
  `UnavailablePinBlocksTurn` therefore apply to **Local turns only**. This
  model does not prove remote vault credential selection matches a local label.
* `SavedAccountsSafe` preserves the entire invented account-to-credential map
  and expected pin through reload, crash, and explicit relaunch. Deliberate
  account removal, sign-out, switching, and token refresh are outside scope.

`RuntimePreserved` checks current mode against intended mode, which only the
explicit local relaunch may change. It does not rewrite the intended mode to
hide an accidental default-driven transition. `NoWrongAccountTurn` checks the
last Local turn's actual account, not merely whether credentials still exist.

## Configurations

| Configuration | Expected | Meaning |
| --- | --- | --- |
| `fixed.cfg` | Pass | Corrected currently running client preserves both Local and Serverless modes, with Local account guards |
| `recovered-upgrade.cfg` | Pass | Legacy client is stopped before the modeled behavior. Explicit local relaunch starts the corrected client before any reload can run |
| `legacy-upgrade.cfg` | Fail `RuntimePreserved` | Old local client drops `--no-serverless`; the new client obeys a Serverless startup default |
| `fail-open-account.cfg` | Fail `NoWrongAccountTurn` | Deliberate mutation drops expected/observed account equality and permits a Local turn on `personal` while pinned to `work` |

**The first upgrade from an already-running old client is not proved safe.**
Installing a new binary or upgrading the daemon cannot fix argv that the old
client constructs before exec. The legacy negative intentionally demonstrates
this. The recovered positive has a different precondition: the user has stopped
the legacy process and explicitly launches the corrected client locally. It is
not an automatic ordinary-reload repair, and it does not restore prior Local
intent for an already-Serverless session without that explicit user action.

## Reproduced TLC results

December 5, 2026, OpenJDK 21.0.13, TLC 2.19 from v1.7.4, one worker,
seed 1, fingerprint polynomial 0. Both positives exhaust their finite graphs.

| Configuration | Generated | Distinct | Result |
| --- | ---: | ---: | --- |
| fixed | 261,046 | 20,568 | Pass, depth 14, queue empty |
| recovered-upgrade | 39,530 | 3,338 | Pass, depth 14, queue empty |
| legacy-upgrade | 574 | 149 | Expected invariant violation, trace depth 3 |
| fail-open-account | 258 | 91 | Expected invariant violation, trace depth 3 |

Legacy trace: `Init(Local, default on, Old) -> RequestReload(unspecified) ->
ExecNewClient(Serverless, New)`, while intended mode remains Local.
Account trace: `Init(Local, expected work) -> ObserveAccount(personal) ->
RunTurn(personal)`. Negative counts stop at the first counterexample and are
not exhaustive graph sizes.

The runner requires exit status **12**, the precise expected invariant, the
initial state, and the expected failing action. It additionally checks the
legacy trace contains Local intent, Serverless runtime, enabled default,
unspecified argument, and both old/new client versions. The account trace must
contain a `personal` turn and a `work` expected pin. Unexpected success, another
violation, Java failure, or a parse error fails the runner.

## Runner integrity and limits

Dependencies: Java, Bash, curl, GNU `sha256sum`, `mktemp`, and `realpath`.
The official **v1.7.4** jar is cached in
`${TLC_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/jcode-tlc}` and verified on every
run. No jar or TLC state is vendored. Downloads use private temporary files and
are published only after verification. A corrupted-cache test confirmed the
runner rejects a non-jar entry before Java starts. State is temporary and
removed on exit. `TLC_RESULTS_DIR` retains full logs.

Pinned SHA-256:
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
Calculated from the official release download and cross-checked with upstream's
published SHA-1 `bee4a54f3ee3d4afc347c3240ec2d9e93b075104`. This gives reproducible
artifact integrity, not independent publisher attestation.

This is a **bounded safety protocol model**, not an extracted proof of Rust,
provider effects, filesystem durability, or remote credential identity. There
is one client, one daemon, two invented saved accounts, two binary versions,
and process generations `0..2` that never wrap. Restart stops at the generation
bound. There are no state-pruning constraints. Deadlock checking is disabled
because boundary states are intentional. No fairness or eventual reconnect
claim is made. Queues, multiple clients, real credentials, token refresh,
partial writes, OS exec failure, and inherited environment details beyond the
runtime default/routing decision are not modeled.

Implementation correspondence:

* `crates/jcode-app-core/src/session_policy.rs`: explicit re-exec mode,
  default precedence, expected/observed pin guard and Serverless BYOK exception.
* `crates/jcode-app-core/src/serverless_client.rs`: `reexec_runtime_arg` and the
  comment explaining why inheriting the environment loses `--no-serverless`.
* `src/cli/dispatch.rs`: startup default resolution and explicit opt-out.
* `crates/jcode-app-core/src/agent/turn_execution.rs`: per-turn saved-account
  mismatch check. Production-code Kani checking is maintained separately.

## Official primary references

* [TLA+ tools repository](https://github.com/tlaplus/tlaplus): official
  command-line `tlc2.TLC` entry point and jar distribution instructions.
* [Pinned v1.7.4 release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4):
  jar identity and published SHA-1 checksum.
* [TLC model configuration source](https://github.com/tlaplus/tlaplus/blob/v1.7.4/tlatools/org.lamport.tlatools/src/tlc2/tool/impl/ModelConfig.java):
  `SPECIFICATION`, `CONSTANTS`, `INVARIANTS`, and `CHECK_DEADLOCK` configuration.
* [TLC exit status mapping](https://github.com/tlaplus/tlaplus/blob/v1.7.4/tlatools/org.lamport.tlatools/src/tlc2/output/EC.java):
  invariant violation status used to distinguish expected counterexamples.

## Shared hosted turn registry

`TurnIsolation.tla` compares tenant A alone with A in a gateway also serving B.
Both use identical session and turn identifiers. At each step A takes the same
operation in both worlds, or B takes one in the shared world only. `SameTurn`
requires A's active flag, stop signal, pending cancellation, progress text and
inbox to agree after every step. The fixed model reaches 196 distinct states.
The runner also requires counterexamples when cancel or inbox writes lose the
tenant component of their key.

The model abstracts progress and inbox contents to their latest origin. It
models one token per tenant, atomic operations and no timer expiry. It assumes
authenticated identities and excludes scheduling, quota exhaustion, admin
reads, transport, task capture and filesystem behavior. It is not a proof of
the Rust implementation or of the entire hosted process.

`cargo test -p jcode-serverless --lib hosted_turn_matches_solo_execution`
replays all 100,000 length-five operation sequences (including every shorter
prefix) on the real registry. It compares A's operation outcomes, signal,
pending cancellation and entire progress snapshot including the private inbox.
This differential check explores sequential operation interleavings, not
thread races inside operations. Run `verification/tla/run.sh` for the models.

## Owner device and GitHub command lifecycles

These bounded protocol models use [Form-generated decisions](WorkspaceGates.tla)
for the common turn/resource binding and Git checks. The transitions, reference
grants, fault controls and expected traces remain separate. Run the
[native Form check](../hosted/form/README.md) before TLC to reject stale gates.
Neither model extracts Rust or verifies the deployed gateway. Each starts
with live authenticated turns for A and B, one identical public session name
and two non-wrapping turn generations per tenant. An operation by either tenant
can interleave between any two steps. `Cancel`, `EndTurn` and `NewTurn` are
distinct revocations, including replacement before the previous turn tears down.

Each model keeps a reference `grant` separate from the implementation's
lookup guards. Revocation clears the grant without removing stale handles
from the inputs. At each successful check the `event` records what was used
and what was authorized **at that instant**. A previously authorized effect
may finish after revocation. Finishing it cannot grant another use.

### Owner device

`OwnerDevice.tla` starts with an online owner socket per tenant under the same
device name, **no selection**, up to two socket generations and at most one
outstanding dispatch per tenant. `Select` explicitly binds a live turn to a
live socket. `Expire` takes the socket offline. `Replace` gives the same name
a new identity, not the old selection. `OwnerDispatchAuthorized` checks the
tenant, turn and socket of every `Dispatch` against the last still-valid
explicit selection. The use point is authorization to enqueue, not presence,
list, wait, or receipt of a result. The model deliberately retains stale picks
even where normal cleanup would clear them.

The corresponding boundaries are turn permits in `remote_exec/sandbox.rs`
and pool selection, `with_current` and `submit` in `remote_exec/mobile_device.rs`
under `crates/jcode-app-core/src/tool`. Owner scope and frame predicates are
separate from the ordering modeled here.

### Sandbox GitHub command

`GitHubCommand.tla` allows up to two distinct command IDs per tenant, one
open command per tenant, one upload and one already-authorized upstream
effect across both tenants. `PrivateSandboxOnly` checks issuance to a verified
private sandbox, not an unverified endpoint or owner device. Every issued
ticket remains available for presentation, even after command drop or turn
revocation. Any peer can present either tenant's ticket. `GitUseAuthorized`
checks the original tenant, live turn, open command and guest egress at
`BeginUpload` and again at `Forward` **after** the upload. Only a ticket and
the immutable ingress observation cross the upload interval, not authority.
`DropCommand` and turn revocation are independent of one another and may
occur during that interval. An upload can also abort without forwarding.

**Network premise:** the trusted sandbox broker identifies the dedicated
guest IPv4 at issuance. Trusted ingress independently identifies the actual
request peer, not a value supplied with the ticket. The two guest addresses
(`192.0.2.1`, `192.0.2.2`) are distinct and not reassigned in the model.
Ingress may also report `unknown`, which never matches. Shared NAT, spoofing,
IP reuse, broker or ingress misidentification and deployment configuration are
not verified. This is not process isolation within the same guest.

The intended boundaries are sandbox-only ticket injection at `submit_sandbox`,
command registration and drop in `crates/jcode-serverless/src/gateway/github.rs`,
and the two lookups in `gateway/github/http.rs`. Authentication, UUID freshness,
correct turn and socket identities, and atomic authorization decisions are
premises. Neither model verifies lock or task races inside steps, timer accuracy,
transport, external effects, or caller coverage. The models check ordering,
not the production predicate implementations checked separately with Kani.
No fairness or eventual completion is required. There is no state pruning.
Deadlock checking is disabled because reaching a bound can be terminal.

### Reproduction and required controls

`verification/tla/run.sh` on December 27, 2026, OpenJDK 21.0.13.1, pinned
TLC 2.19, one worker, seed 1, fingerprint polynomial 0:

| Configuration | Generated | Distinct | Depth | Required result |
| --- | ---: | ---: | ---: | --- |
| `owner-fixed` | 186,537 | 31,860 | 15 | Pass, queue empty |
| `github-fixed` | 215,521 | 39,603 | 17 | Pass, queue empty |
| `owner-witness` | 67,384 | 15,069 | 9 | Reach `FinishAfterCancel` |
| `github-witness` | 12,903 | 4,295 | 8 | Reach `FinishAfterEnd` |

The witness configs retain the fixed protocol and safety invariants. They add
the negation of a desired reachable state. TLC must violate `NoOwnerWitness`
when A finishes after cancellation on turn 2 and socket 2 while B has a call
running. It must violate `NoGitWitness` when A finishes after turn end while
B has an upload pending. Thus denying every operation cannot pass. Witness
counts stop at the first trace, not graph exhaustion.

Every mutation below must produce TLC status 12, the named invariant and
scenario-specific evidence in the trace. A parse failure, an unexpected
success or a different invariant violation fails the runner.

| Configurations (`.cfg`) | Required invariant violation | Fault shown |
| --- | --- | --- |
| `owner-tenant`, `owner-implicit` | `OwnerDispatchAuthorized` | B uses A's slot, or dispatch without any selection |
| `owner-name`, `owner-expired` | `OwnerDispatchAuthorized` | Retarget by name after replacement, or ignore expiry |
| `owner-cancelled`, `owner-ended`, `owner-inherit` | `OwnerDispatchAuthorized` | Reuse after cancel, end, or installation of a new turn |
| `github-owner`, `github-unverified` | `PrivateSandboxOnly` | Issue to an owner device or unverified target |
| `github-egress` | `GitUseAuthorized` | B's guest presents A's ticket |
| `github-turn`, `github-command` | `GitUseAuthorized` | A new live turn or open command admits an old ticket |
| `github-post-command`, `github-post-turn` | `GitUseAuthorized` | Forward despite command drop or cancellation during upload |
