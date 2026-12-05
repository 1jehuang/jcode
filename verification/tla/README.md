# Reload, explicit recovery, and saved-account safety

Run from any directory:

```sh
./verification/tla/run.sh
# Optional: retain complete TLC output outside the checkout.
TLC_RESULTS_DIR="$HOME/tlc-results" ./verification/tla/run.sh
```

Dependencies: Java, Bash, curl, GNU `sha256sum`, `mktemp`, and `realpath`.
The runner downloads the official **v1.7.4** `tla2tools.jar` into
`${TLC_CACHE_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/jcode-tlc}`. No jar is vendored.
Every invocation verifies SHA-256, including cached jars. A bad cache fails
closed instead of silently replacing it. Concurrent downloads use private
files and publish only after verification. Model-checker state is temporary
and removed on exit. Use `TLC_RESULTS_DIR` to keep the logs.

The pinned artifact SHA-256 is
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
It was calculated from the official release download and cross-checked against
that release's published SHA-1
`bee4a54f3ee3d4afc347c3240ec2d9e93b075104`. This is reproducibility and download
integrity, not an independent cryptographic attestation of the publisher.
A separate corrupted-cache test also confirmed the runner rejects a non-jar
cache entry with `TLC cache SHA-256 mismatch` before invoking Java.

## Configurations and what they claim

| Configuration | Expected | Meaning |
| --- | --- | --- |
| `fixed.cfg` | Pass | Corrected protocol, including an old-version client executing a safe handoff into a new client |
| `recovered-upgrade.cfg` | Pass | Old client has already been stopped externally. Restart selects the new client. Legacy behavior remains enabled for old clients, but no old process can execute it |
| `legacy-reload.cfg` | Fail `RemoteIsolation` | Legacy reload can activate an unintended local provider in a daemon-attached client |
| `legacy-upgrade.cfg` | Fail `RemoteIsolation` | Old client remains executable during upgrade. A new binary or daemon cannot retroactively prevent its unsafe action |
| `account-loss.cfg` | Fail `SavedAccountsSafe` | Deliberate mutation deletes saved credentials during re-exec. Tests the account invariant, not a claim that current production reload deletes credentials |

**A passing corrected model is not a claim that an arbitrary already-running
legacy client upgrades safely today.** `fixed.cfg` disables the legacy action
as a protocol precondition. `recovered-upgrade.cfg` instead requires an external
stop/relaunch boundary before the modeled behavior begins. Neither precondition
can be established merely by updating the daemon on disk. The legacy-upgrade
counterexample intentionally keeps this distinction visible.

The two positive checks exhaust the finite reachable state graph. Each negative
check must return TLC invariant-violation exit status **12**, name the expected
invariant, and print an initial state and the expected failing transition marker.
A parse failure, Java failure, different violation, or unexpectedly passing
negative is a runner failure. TLC traces contain only invented account names
and opaque credential tokens, never real credentials.

## State and action interpretation

* The model represents one daemon-attached client, one persisted session, two
  saved accounts (`personal`, `work`), two client binary versions, and two daemon
  binary versions. An account is identified independently from its credential.
* Client and daemon generations are independent, monotonically increasing
  process incarnations in `0..2`. They are not version strings. Crash leaves
  persisted session intent and saved credentials intact. Restart creates a new
  generation. Stale history events do not authorize reattachment. Epoch checking
  is an abstraction of connection/ownership validation, not a claim that the
  wire protocol literally carries these fields.
* `RequestReload` and `ExecNewClient` preserve session identity, tool history,
  selected account, and every saved credential. They must not create a local
  provider or conflate reload with user-requested transcript recovery.
* `UserRecover` is the separate **explicit user action** that selects a fresh
  recovered session and strips tool history. It does not erase saved accounts
  or silently select another identity. It is distinct from process restart in
  `recovered-upgrade.cfg` and from automatic reconnect/history replay.
* `AccountUnavailable` marks availability separately from identity. Loss of
  authentication/network availability is not permission to delete credentials
  or silently switch accounts. Deliberate user account switching, sign-out,
  credential refresh, and account removal are outside this model.
* `RemoteIsolation` forbids a daemon-attached shell from activating a local
  provider. `RecoveryRequiresUser` prevents any ordinary reload, crash, restart,
  or history replay from creating the recovered session or stripping tools.
  `SavedAccountsSafe` preserves the complete account-to-credential map and
  selected account, even after availability failure and explicit recovery.

## Relationship to code and limits

Read the model as a protocol specification, not an automatically extracted
proof of Rust or filesystem behavior. Relevant implementation boundaries:

* `crates/jcode-tui/src/tui/app/tui_lifecycle_runtime.rs`: reload session handoff
  and runtime-mode predicates.
* `crates/jcode-tui/src/tui/app/tui_lifecycle_remote_startup.rs`: remote startup
  and inert runtime provider boundary.
* `crates/jcode-tui/src/tui/app/conversation_state.rs`:
  `recover_session_without_tools`, the separate explicit transcript recovery.
* `crates/jcode-tui/src/tui/app/auth_account_commands.rs`: deliberate account
  management, intentionally not authorized by this model's reload action.

The legacy transition is a behavioral negative control of the unintended
remote-to-local runtime escape, not a line-by-line replay of every release's
reload implementation. A code-level refinement relation would be needed to
claim the complete current implementation satisfies the model.

This is a **bounded safety** check, not liveness, memory safety, or end-to-end
runtime testing. There is no fairness assumption. Infinite crashes or waiting
are permitted. Generations do not wrap, and restart is disabled at the bound.
Deadlock checking is disabled because generation-bound terminal states are
intentional. No model constraint silently prunes intermediate states. The model
does not include multiple concurrent clients, request queues, token refresh,
partial filesystem writes, actual provider effects, or OS exec failure. Saved
state is assumed atomic and durable. Increasing bounds or adding processes
requires a fresh run and does not follow from these results.

## Reproduced results

Checked December 5, 2026 with OpenJDK 21.0.13, TLC 2.19 (v1.7.4), one worker,
fixed seed 1 and fingerprint polynomial 0:

| Configuration | Generated | Distinct | Result |
| --- | ---: | ---: | --- |
| fixed | 5,259 | 1,067 | Pass, graph depth 13, queue empty |
| recovered-upgrade | 3,548 | 756 | Pass, queue empty |
| legacy-reload | 9 | 9 | Expected violation, trace depth 3 |
| legacy-upgrade | 435 | 173 | Expected violation, trace depth 5 |
| account-loss | 9 | 9 | Expected violation, trace depth 3 |

The reload negative trace is `Init -> RequestReload -> LegacyLocalFallback`.
The upgrade negative is `Init -> UpgradeDaemon -> ReceiveCurrentHistory ->
RequestReload -> LegacyLocalFallback`, with the old client and new daemon
coexisting at the unsafe transition. The runner requires upgrade evidence.
The account negative is `Init -> RequestReload -> ExecNewClient`, with the saved
map empty in the last state. Negative runs stop at the first counterexample,
so their counts are not exhaustive graph sizes.

## Official primary references

* [TLA+ tools repository and command-line usage](https://github.com/tlaplus/tlaplus):
  the official `tlc2.TLC` entry point and jar distribution instructions.
* [Pinned v1.7.4 release](https://github.com/tlaplus/tlaplus/releases/tag/v1.7.4):
  upstream release identity, downloadable jar, and published SHA-1 checksum.
* [TLC model configuration source](https://github.com/tlaplus/tlaplus/blob/v1.7.4/tlatools/org.lamport.tlatools/src/tlc2/tool/impl/ModelConfig.java):
  `SPECIFICATION`, `CONSTANTS`, `INVARIANTS`, and `CHECK_DEADLOCK` configuration.
* [TLC error-to-exit-status mapping](https://github.com/tlaplus/tlaplus/blob/v1.7.4/tlatools/org.lamport.tlatools/src/tlc2/output/EC.java):
  invariant violation exit status used by the negative-control runner.
