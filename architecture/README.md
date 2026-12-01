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

`--ratchet` modifies `--changed-from` into a no-new-debt gate, so the legacy header, record and extraction debt (mostly upstream-origin files) is never paid by mass edits:

- Governed paths, those recorded in the ownership manifests under `architecture/`, keep every finding.
- Added paths (`git diff --find-renames --diff-filter=A` against the base) keep only `missing first-comment Purpose header` and `>500 physical lines without reviewed extraction decision`. Any `Purpose:` first comment satisfies the header rule until the file gets a record.
- Modified ungoverned legacy paths, renames included, carry no header, record or extraction findings. Growth of legacy files stays bounded by `scripts/check_code_size_budget.py` (1,200 lines).
- Stale, missing and removed inventory ledger rows are ignored. Root regenerates the ledger with `--write-ledger`.
- Global findings (schema, graph/layering, cycles touching scope, unknown classification) still fail. The report lists the scoped `added` and `governed` paths under `ratchet`.

CI runs the ratchet against the PR base or previous push SHA. `scripts/git-hooks/pre-push` runs it after the Gitleaks scan on each pushed commit, exported from the object store into a temporary tree so uncommitted edits never count. The base is the merge base of the remote and pushed commits; a new branch (all-zero remote oid) or an unknown remote oid uses the merge base with `origin/master`. Commits whose checker predates `--ratchet` are left to CI. Install the hook with `cp scripts/git-hooks/pre-push .git/hooks/pre-push`; linked worktrees share it.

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

## Inventory cohorts and ledger version 1

`architecture/inventory-cohorts.json` is the reviewed M0 rules file. `cohorts` declares each owner cohort with a `phase` (`00` to `08`) and `evidence`. A domain corridor (`01` to `08`) must cite its `harmonizationplan/0N-` phase document and use the `phaseNN-` name prefix. Residual crate and language cohorts stay under phase 00 and may use the `{build}` or `{language}` placeholder. `rules` are ordered and the first match wins. In `patterns`, `**` crosses directories and `*` and `?` stay inside one segment. A rule may set `build_identity`, otherwise the nearest `Cargo.toml` `[package]` name or `package.json` name applies, falling back to `repository`. `classification: vendor` requires a `vendor_policy` (upstream, license, provenance, policy, adapter_boundary). `classification: generated` requires a `generator`, either a tracked path or `external: <tool>`. Without an explicit rule, classification derives from inventory facts only (code, test, fixture, build-script, sql, schema, template, doc, config, asset). Paths never become vendor or generated automatically. An override that contradicts the code/artifact inventory fails. A per-file record with kind `vendor` or `generated` needs the matching cohort classification.

The checker run fails for any tracked file without a cohort (`unknown ownership, no inventory cohort rule`, or the existing `unknown source ownership` for code). A cohort-owned code file without a per-file record reports `per-file ownership record pending in cohort <cohort> (M2 remediation debt)`. That is still a failing finding: scoped `--only` and plain `--changed-from` runs keep requiring records, headers and extraction decisions for selected files; `--ratchet` narrows this as described above. `summary.categories` counts unknown ownership, unknown classification, record, header and extraction debt, ledger staleness and other findings separately.

`architecture/inventory-ledger.json` is generated, one row per tracked file with the `columns` path, classification, language (artifact suffix when not code), build identity, cohort, phase, owner (per-file record owner, otherwise the cohort), physical lines, record status (`reviewed`, `pending`, `not-required`) and header status. Regenerate it with `python3 -m scripts.architecture.check --write-ledger`. A changed or missing row is reported under that file's path. A row for a removed path, and a missing ledger, are global errors. After the ledger is first staged, regenerate once more so that it records its own row. Every commit that changes a tracked file's row must include the regenerated ledger.

## Limits

Rust `mod/use/include` extraction is lexical candidate evidence only. Macro resolution, cfg, Cargo package edges, dynamic registrations and non-Python language import freshness still need reviewed typed records and stronger extractors. No semantic call graph is claimed. Companion repositories require separate invocation and explicit metadata. The current tool inventories artifacts separately but does not infer semantic generator ownership from text markers. Unknown extensions fail visibly.
