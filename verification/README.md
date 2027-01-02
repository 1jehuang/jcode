# Session safety verification

For **owner laptops and GitHub**, start with the [native Form specification](hosted/form/README.md):

```sh
python3 -B verification/hosted/form/verify.py
```

It checks the lifecycle proofs and generated decisions used by Kani, TLC
and Z3. See the [hosted isolation ledger](hosted/README.md) for the full
reproduction commands and limits. The session reload checks below are separate.
These checks do **not** certify the whole application, repair an already-switched
session, or replace live account-restoration and inference acceptance tests.

## Run the session reload checks

Install the pinned Kani release using its official installer:

```sh
cargo install --locked kani-verifier --version 0.68.0
cargo kani setup
```

From the repository root:

```sh
python3 -m unittest discover -s verification/kani -p 'test_*.py'
python3 verification/kani/check.py
verification/tla/run.sh
```

Kani requires its supported Linux/macOS target and Rust via rustup. The TLC
runner requires Java and downloads a checksum-pinned official jar. See
[the lifecycle model documentation](tla/README.md) for its exact finite state
space, assumptions, positive cases, and required counterexamples.

CI runs both checkers and retains their logs. Missing tools, unexpected tool
versions, compiler errors, timeouts, and unexpected negative-control outcomes
are failures, never evidence of a proof.

## Kani: production policy, not a copied implementation

`kani/session_policy.rs` includes
`crates/jcode-app-core/src/session_policy.rs` directly with `#[path]`. The same
functions are called by CLI startup, reload argument selection, and the model
turn's saved-account safety guard. This extraction does not change routing
behavior or relax the existing serverless BYOK exception.

| Harness | Checked domain | Assertion |
| --- | --- | --- |
| replacement mode | Every current-mode/startup-default Boolean combination | An explicit mode flag is emitted and startup preserves the current mode |
| startup defaults | All five Boolean inputs, including conflicting explicit flags | Explicit routes suppress default selection and do not evaluate its callback |
| local account pin | Expected/observed labels in `{None, "", "otter", "other"}` and both BYOK values | A local pinned account must match, including rejecting a missing observed account |
| legacy upgrade witness | Local launch with no explicit mode and serverless default enabled | Demonstrates that the unsafe legacy transition remains possible |

The account labels represent missing, empty, matching, and distinct identity
classes. This checks those concrete representatives, not arbitrary UTF-8
parsing or all possible strings. The Boolean domains are exhaustive. Standard
library loops use an explicit unwind bound of 32, with Kani's unwinding and
default safety checks **enabled**. A reachable unsupported construct or an
insufficient unwind bound must fail verification. There are no verifier stubs.

The runner copies source into temporary directories and requires these actual
production-source mutations to fail the corresponding named assertion:

1. Omit `--no-serverless` from the local replacement argument.
2. Ignore the explicit local opt-out when selecting a startup default.
3. Make the saved-account mismatch guard fail open.

A generic nonzero exit status is not sufficient for a negative control. The
runner checks the failed property's description and verifier failure marker.
All logs, the production and harness SHA-256 values, and a summary are retained
under the printed artifacts directory. Mutations never edit the checkout.

## What is intentionally not proven

* The policy proof assumes callers supply the correct current-mode and account
  observations. Environment normalization, provider construction, account-label
  parsing, OS exec, command assembly, and caller coverage still need tests.
* The serverless BYOK exception delegates identity selection to the remote
  credential system. It is not proof that a remote credential matches a local
  saved-account pin.
* The lifecycle specification is a separately written finite abstraction.
  There is no automatic refinement proof from that model to the Rust code.
* Credential availability, refresh, concurrent processes, partial writes,
  networking, leases, and successful live inference are not certified by the
  Kani checks. TLC's additional modeled assumptions are documented separately.
* An old running binary still executes its old handoff code. Installing a
  fixed binary cannot retroactively prove that first upgrade safe. Explicit
  local relaunch is distinct from preserving whatever runtime is current.

Keep the existing Rust account-guard and hot-exec regression tests, the real
PTY reload acceptance, and live before/after account-restoration checks. New
routing/lifecycle changes should update the relevant property and add a
counterexample-producing negative control before being called verified.

Verus is intentionally deferred. Add another verification stack only when a
specific stable implementation invariant requires it.

## Initial validation, December 5, 2026

* Kani 0.68.0 / CBMC 6.11.0: four harnesses passed, with all three required
  production-source mutations rejected. Six checker contract tests passed.
* TLC 2.19 (v1.7.4): `fixed` (20,568 distinct states) and `recovered-upgrade`
  (3,338) exhausted with no error. `legacy-upgrade` and `fail-open-account`
  produced the required `RuntimePreserved` and `NoWrongAccountTurn`
  counterexamples. Re-run locally on December 5 with identical counts.
* The proof workflow ran successfully on GitHub Actions, including installation
  of pinned tooling and retained evidence, rather than only local YAML linting.
* Hosted `justrust check -p jcode-app-core -p jcode` passed. Targeted policy,
  saved-account mismatch, hot-exec, startup-default, and runtime-observation
  regression filters passed.
* Hosted `justrust clippy -p jcode-app-core --no-deps -- -D warnings` passed.
  The broader command also targeting `jcode` was blocked by 13 existing root
  CLI lint errors, including unused imports and disallowed `std::env` calls.
  Those unrelated errors were not silenced or folded into this change.

These results do not assert that the user's original saved account was
restored or that a live inference request succeeded. That recovery workflow is
a separate acceptance requirement.

## Primary references

* [Kani installation](https://model-checking.github.io/kani/install-guide.html)
* [Kani standalone usage and harnesses](https://model-checking.github.io/kani/usage.html)
* [Kani loop unwinding](https://model-checking.github.io/kani/tutorial-loop-unwinding.html)
* [Official TLA+ tools](https://github.com/tlaplus/tlaplus)

See [shared hosted runtime isolation](hosted/README.md) for the separate tenant proofs, tests and remaining assumptions.
