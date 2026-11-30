# Architecture gate contract

Run from repository root with Python 3.9 or newer:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m scripts.architecture.check --output architecture/inventory-current.json
PYTHONDONTWRITEBYTECODE=1 python3 -m scripts.architecture.check --only crates/example/src/lib.rs
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest scripts.test_architecture -v
```

Exit 0 means the selected gate passed, 1 means policy findings, 2 means invalid input or operational failure. Discovery uses `git ls-files -z --cached`, including index additions. Untracked source is intentionally absent until the integrator stages it. Current worktree bytes, not index blobs, supply counts and hashes. Deleted tracked paths and symlinks fail. Paths with newlines are preserved. Reports contain no timestamps and sort paths and errors.

`--only` is repeatable and checks tracked paths. It retains the full inventory and full summary in its report but filters the error array and adds `scope_errors`. It cannot establish release readiness. Unknown requested paths fail. Full gate must pass before release. Root owns staging and CI integration.

`--changed-from <base>` resolves a commit and selects tracked worktree/index changes relative to it, including staged additions. Use the PR merge base or push previous SHA and fetch that history in CI. Invalid/missing bases exit 2. Both scoped modes retain global schema, graph/layering and unknown-classification failures. Full release evidence remains in `release_errors`.

Ownership files may explicitly `includes` flat sibling version-1 fragments. Duplicate source records, recursive includes and unsafe paths fail. Fragment references activate only when their source closure is staged.

## Ownership version 1

`architecture/module-ownership.json` has `version: 1` and `files`, keyed by exact repository path. Every code record needs:

- `owner`, `role`, `build_identity`, `purpose`, `invariants`: nonempty reviewed strings.
- `kind`: `first-party`, `vendor`, `generated`, or `artifact`. Source files must never use `artifact`.
- `reusable`: boolean. Reusable files require inbound trees.
- `public_api`, `tests`, `registrations`: explicit string arrays, including empty arrays. Test entries are real repository paths.
- `outbound`: array of edges with `target`, `kind`, `usage`, `evidence`.

Internal targets are exact repository paths. External targets start `external: ` and name a package/module. Edge kinds are `static`, `dynamic`, `include`, `macro`, `conditional`, `host-service`. Usage is `runtime`, `build`, or `test`. Evidence names a concrete source or registration. Python static imports additionally use whitespace-delimited `import:module` evidence tokens, including relative dots. `from . import leaf` uses `import:.leaf`. Compile-time `__future__` directives are excluded. Current Python AST checking verifies import coverage, not arbitrary dynamic loading or call effects.

Vendor and generated records require `provenance`, `policy`, `adapter_boundary`. Vendor classification never follows automatically from a path or marker. A maintained fork should be first-party. Generated outputs retain first-party header/review requirements. No vendor source or original research inventory is edited by this tool.

## Header version 1

Comments use the source language. Only leading comments, optional shebang/encoding and legal notices precede the header. Purpose and invariants match reviewed metadata exactly. Trees use full repository path roots, sorted direct targets and `├──` / `└──` branches. External targets append `[runtime]`, `[build]` or `[test]`. Empty trees contain `└── none`. Reusable files append an inbound tree derived from all reviewed outbound records. Example:

```rust
//! Purpose: Validate a stored revision before admitting a mutation.
//! Invariants: Revision checking precedes the storage effect.
//! Outbound module/file tree:
//! crates/example/src/revision.rs
//! └── none
//! Inbound consuming file tree:
//! crates/example/src/revision.rs
//! └── crates/example/src/mutate.rs
```

The renderer only renders supplied metadata. It never invents purpose text. Header validity proves consistency with reviewed records, not semantic completeness of the whole program.

## Extraction version 1

Physical lines count LF bytes plus one for a final unterminated line. Empty input is zero, CRLF is one terminator, bare CR is data. Blank lines, comments and inline tests all count. This agrees with the existing UTF-8 Rust line iterator on normal LF/CRLF sources. The preserved historical `bytes.splitlines()` inventory can differ for bare CR or other byte separators and remains original evidence.

`architecture/extraction-decisions.json` uses `version: 1`, `files` keyed by source path. Files over 500 require `owner`, `reviewer`, `responsibilities`, `caller_effect_paths`, `state_authority`, `interfaces`, `destinations`, `checks`, `migration`, `rollback`, `alternatives` as nonempty reviewed evidence strings. A passing retained-large-file decision has `disposition: bounded-exception`, exact `sha256`, `reason`, `rereview_trigger`, integer `max_lines`, and future ISO `expires`. Changed bytes, expired bounds or mismatched owners invalidate it. `extract` remains failing until source is within budget. New paths inherit nothing. Empty ledger deliberately grants no legacy exemption.

An edge with `kind: declaration` must also carry `relation: module-declaration` and reviewed source evidence. It represents module registration, not a runtime call. Headers and reverse trees retain these edges. Graph reports preserve every internal file reference in `references`; production SCC/layering checks use `execution_edges`, which exclude explicit declarations and test usage. True runtime edges between the same files still form a failing cycle. Cycles touching changed scope always fail, even under a legacy report-only full policy.

`architecture/dependency-boundaries.json` accepts `reject_cycles` and `forbidden` owner rules with `from_owner`, `to_owner`, `reason`. SCCs are always reported. Initial policy reports cycles without rejecting them and declares no invented ownership layering. Root must review actual domain rules.

## Limits

Rust `mod/use/include` extraction is lexical candidate evidence only. Macro resolution, cfg, Cargo package edges, dynamic registrations and non-Python language import freshness still need reviewed typed records and stronger extractors. No semantic call graph is claimed. Companion repositories require separate invocation and explicit metadata. The current tool inventories artifacts separately but does not infer semantic generator ownership from text markers. Unknown extensions fail visibly.
