# Architecture implementation lane

## Current checkpoint, 2026-11-30

The stdlib gate now includes deterministic tracked-byte inventory, explicit fragment ownership, exact reviewed headers, Python AST import evidence, lexical Rust module/include freshness, typed reference/execution graphs, SCC/layering checks, hash/expiry-bound extraction reviews, and changed-revision selection. CLI/schema contract is `architecture/README.md`.

Validation with system Python3.9: `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest scripts.test_architecture -q` passes22 tests. Fixtures use automatically cleaned TemporaryDirectory Git repositories. A real Rust inner-attribute rendering failure was repaired with a regression that also preserves shebang refusal and renderer idempotence.

Actual CLI checks passed with exit0 for `--only crates/jcode-base/src/config/config_file.rs --only crates/jcode-base/src/config/config_transaction.rs` and separately `--only scripts/architecture/check.py --only scripts/architecture/render_headers.py --only scripts/test_architecture.py`. These checks retain the complete inventory and release findings. They are scoped integration evidence, not release qualification.

The actual `--changed-from 5116320c9b` gate exits1 with134 findings at this checkpoint:67 missing source owners,42 missing first-comment Purpose headers,25 oversized files without reviewed extraction decisions. Global schema errors and reviewed graph SCCs are empty. `architecture/firstwave-status.json` is root-owned disposable evidence and may be refreshed by the coordinator. No complete first-wave or production closure is claimed.

Registered first-wave fragments cover ACP control helpers, immutable artifacts, CI, config, extensions, gateway, kernel, protocol facade, catalog helpers, three session services, TUI completion and durable workflows. Headers were rendered only for exact paths notified to root and released from Cargo/domain writers. The root and domain workers removed the observed gateway, ambient delivery and completion SCCs through real source extraction. Metadata preserves actual remaining runtime edges and marks only explicit module registration as declaration. No cycle exemptions or invented domain layering were introduced.

Root explicitly approved the seven-day CI orchestration extraction checkpoint recorded in `implementation/ci.md`, plus rereview of its hook fixture/import cleanup. Exact hashes and expiry remain enforced. The architecture lane did not run Cargo, stage files, commit, push, edit workflows or restart a daemon. Root owns those operations.

## Remaining requirements

- Complete reviewed ownership/header closure for all changed first-wave sources, including policy, provider runtime, residual session/client adapters and ACP facade. Existing registered records passing does not cover these files.
- Full per-file oversized-source review and cohesive extraction with true caller/effect boundaries. No blanket legacy exemptions or fabricated reviewer claims.
- Full tracked repository remediation and release qualification. Historical initial scan observed3,089 unknown source owners and831 oversized sources. Counts change with staged closure and current bytes. Original inventory evidence is untouched at `docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json`.
- Cargo package evidence, stronger language-aware Rust resolution, non-Python extractors, dynamic/cfg/macro/service evidence and runtime traces. Rust declaration candidates remain lexical, not semantic call resolution.
- Reviewed domain layering, orphan and duplicate-service analysis, companion repository invocation and semantic generator/template ownership.
- Root's consolidated Cargo validation and hosted CI. Scoped Python checks do not replace either.
