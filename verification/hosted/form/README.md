# Tenant access in native Form

Run from the Jcode root on Linux x86-64 with Python 3.10 or newer:

```sh
python3 -B -m unittest discover -s verification/hosted/form
python3 -B verification/hosted/form/verify.py
```

The runner checks a specific Form compiler and nine library modules by SHA-256
before running anything. Set `FORM_LANG_DIR` to a matching Form checkout for
offline use, or leave it unset to fetch the pinned files from GitHub. A local
mismatch is an error. The [pin](toolchain.py) includes the lease library added
after the 0.7.0 tag. This is native Form, independent of the earlier Lean
examples in the parent directory. Use `--artifacts NEW_DIRECTORY` to keep logs.

- [Gates](Gates.form) is the decision specification. Account, turn, liveness,
  selection, device, guest, source and Git decisions consume observations, not
  raw request bytes. A missing or mismatched input must not grant authority.
- [Registry](Registry.form) uses Form's `Lease` library. A slot names a resource,
  a generation denotes its immutable registration identity, and owner zero
  means empty. A valid pin checks both owner and generation in both directions.
  Reusing a name or ticket does not resurrect a pin, even for the same owner.
- [Projection](Projection.form) proves that after any finite sequence of
  scoped writes, observing one tenant's row agrees with a solo run skipping
  foreign writes. Both runs start from the same row and see the same own events.
- [Search](Search.form) requires a binding and exact account and session match.
  For a fixed query, any report computed over that row agrees with the solo
  report regardless of host data. This models a scoped read, not filesystem
  behavior, timing, or a proof that the Rust reader implements that projection.
- [Workspace](Workspace.form) checks a laptop's explicit selection, renewal and dispatch,
  including continued use of the same turn and link across a fresh account check,
  and a private Git command's issuance, admission and forwarding. An owner
  job claim needs both live grants, the original selection, a timely unclaimed
  job and an exact predecessor, chat and request ID. The proofs take timing
  and consumption as observations, not as guarantees about the timer or lock.
  The inference gates require a live detached original registration, a matching
  job and a timely join. A reader can acknowledge only a retained prefix, and
  consume only its immediate successor. These are decision proofs, not a
  model of the provider, network, clocks, or disk durability. The upload
  retains the original source but checks liveness again. The proof does not
  revoke work that has already passed its final check.
- [Access](Access.form) connects both results: any write to the pinned slot
  between checks strictly increases its generation, contradicting stability.
  Concrete cases include successful use after a different tenant drops an
  identically named slot. Deliberately weakened definitions must fail at the
  named theorem, not merely cause a nonzero compiler exit.

## One decision specification, three consumers

Edit `Gates.form` and its independent theorems first. Run
`python3 -B verification/hosted/form/verify.py --write-bindings`, review the
small generated diff, then rerun the normal verification command. **Never
regenerate in CI.** The default command compares all three files byte for byte.

The ten current gates have 76 Boolean input combinations in total. The
[exporter](bridge.py) asks Form to evaluate every row, then submits the results
back to the proof checker as individual positive or negative theorems. A bad
answer from the evaluator cannot pass this replay. The exporter accepts a
single qualifying tuple per gate and emits a conjunction of its literals.
Changing that restriction requires reviewing the exporter and its tests.

| Consumer | Derived from Form | Independent evidence retained |
| --- | --- | --- |
| [Kani](../../kani/isolation.rs) | [Nine expected decisions](../../kani/form_gates.rs) | Calls the actual Rust guards with symbolic identity, deadline and address inputs. Includes scope/frame checks and 18 source faults. |
| [Z3](../workspace.py) | [Binding and Git guards](../form_gates.py) | Shared arrays, projected solo registry, UUID reuse and egress reassignment. |
| [TLC](../../tla/README.md) | [Binding and Git guards](../../tla/WorkspaceGates.tla) | Interleavings, stale handles, reference grants, fault traces and completion after revocation. |

The tests still check the real consumers. The certificate establishes the
Form truth table, **not** the exporter, backend languages, or translation of
Rust observations to these inputs. Those small interfaces remain trusted.
No generator or Form dependency is linked into the gateway.

**Boundary:** This models atomic writes, scoped non-aliasing slot assignments,
fresh identities without wrap, authenticated actors, reliable clock/connection
observations and immutable broker bindings. The address-to-tenant function
assumes trusted ingress and exclusive guest egress **per account**, not per
session. These are not proofs of Rust caller coverage, pointer lifetimes,
transport, locks, the host OS, credential secrecy or the deployed binary.
See the [implementation ledger](../README.md) for complementary checks.
