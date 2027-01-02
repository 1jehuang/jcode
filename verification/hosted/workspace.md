# Shared laptop and Git registries

Start with the [native Form specification](form/README.md). This Z3 refinement
uses the generated `bound` and `git` decisions for the shared registry. It keeps
separate solo-route expectations, array updates and fault witnesses. It does
not extract the maps from production Rust.

From the repository root (with the pinned solver cached):

```sh
python3 -B verification/hosted/form/verify.py
uv run --offline --no-project --with z3-solver==4.13.4.0 python verification/hosted/workspace.py
```

For each registry the script checks the empty base, then checks pointwise that
`project(shared_step(s, event)) == solo_step(project(s), event)` and that row
invariants survive. The solo step skips foreign writes. The probe and actor are
arbitrary, with no finite bounds on owners, sessions, names or identities.
Consequently, by induction over finite sequences of these atomic events, each
owner's routes match a solo run with the same own inputs, allocations and
external outcomes. Public names and session labels may coincide.

* `remote_exec/{mobile_device,sandbox}.rs`: project the tenant's entire device
  pool and each scoped session's weak permit and selected socket. A turn models
  the matching permit/workspace identity, not the session label. Installing a
  turn clears the pin. Dispatch uses the exact online pin, never a same-name
  replacement. Assume removed clients are revoked. Blocked and empty selections
  both mean no laptop route here.
* `gateway/github.rs`: project the flat UUID table by tenant. Each vacant-ID
  insert binds the credential turn to the exact tenant and session of an
  immutable broker channel. Drops belong to the issuing guard. The egress
  address stays exclusive to the **tenant** until its commands are removed.
  Trusted ingress supplies an independent source or none. It cannot identify a
  chat within that tenant. A known foreign tenant's ID must not route. After
  upload the table and liveness can change arbitrarily: only the admitted
  command pointer with live access may route. Its identity stands for immutable
  credentials, not their bytes.

This manual model assumes authenticated bindings, injective scoped keys,
immutable object identities, serialized registry events and accurate external
liveness (weak upgrade, authorization, grant scope, expiry and connectivity).
It does not prove Rust correspondence, locks, transport, secret handling,
upstream effects, availability, traffic or timing isolation.

Expected: 15 `PROVED` (unsatisfiable violations) and 10 `WITNESS`. Nine faults
include cross-owner writes, stale teardown, name or UUID reuse, missing source
checks, cross-tenant egress sharing and cached authority. The positive witness
allows two sessions of one tenant to share a guest address. Unknown results,
timeouts and missing witnesses fail the run.
