# Tenant access in native Form

Run from the Jcode root on Linux x86-64 with Python 3:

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
- [Workspace](Workspace.form) checks a laptop's explicit selection and dispatch,
  and a private Git command's issuance, admission and forwarding. The upload
  retains the original source but checks liveness again. The proof does not
  revoke work that has already passed its final check.
- [Access](Access.form) connects both results: any write to the pinned slot
  between checks strictly increases its generation, contradicting stability.
  Concrete cases include successful use after a different tenant drops an
  identically named slot. Deliberately weakened definitions must fail at the
  named theorem, not merely cause a nonzero compiler exit.

**Boundary:** This models atomic writes, scoped non-aliasing slot assignments,
fresh identities without wrap, authenticated actors, reliable clock/connection
observations and immutable broker bindings. The address-to-tenant function
assumes trusted ingress and exclusive guest egress **per account**, not per
session. These are not proofs of Rust caller coverage, pointer lifetimes,
transport, locks, the host OS, credential secrecy or the deployed binary.
See the [implementation ledger](../README.md) for complementary checks.
