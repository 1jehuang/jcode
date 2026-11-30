# Architecture implementation lane

Implemented `scripts/architecture/{physical_lines,inventory,manifest,headers,edges,graph,extraction_ledger,check}.py`, `scripts/test_architecture.py`, and versioned metadata under `architecture/`. CLI/schema contract is in `architecture/README.md`. No existing scripts, CI, Cargo files, source modules, original inventory, vendor attribution or git state changed by this lane.

Validation on 2026-11-30: `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest scripts.test_architecture -v` passed 14 tests on system Python 3.9. Tests use owned TemporaryDirectory Git repositories and clean them automatically. Actual package metadata/header/import coverage passes, including all new files <=500 lines. No external dependencies added.

Repository CLI `python3 -m scripts.architecture.check --output architecture/inventory-current.json` exited 1. Observed index snapshot: 3,881 tracked paths, 3,089 code files, 831 oversized code files, zero unknown classifications. There are 7,036 findings: 3,089 unknown owners, 3,082 missing purpose headers, 831 missing extraction reviews, plus 34 metadata/graph references to this lane's nine unstaged code files. Counts describe the measured tracked worktree, not the preserved 3,040/829 historical baseline. Integrator must stage new files and rerun. Original evidence remains untouched at `docs/audits/slashcommands/harmonizationplan/research/code-file-inventory.json`.

Unfinished requirements outside this package milestone:

- Root integration into shared scripts/CI and staged changed-file selection. `--only` accepts repeated exact tracked paths, retains release_errors and full inventory. It is not release qualification.
- Reviewed domain/residual ownership closure, actual purpose/invariants, all first-party >500 assessments, reviewed vendor/generated provenance and adapters. No legacy exemptions granted.
- Cargo package evidence, language-aware Rust resolution and non-Python extractors, dynamic/cfg/macro/service evidence and actual runtime traces. Rust candidates are explicitly lexical and dependency completeness remains unresolved.
- Real domain layering policy, orphan analysis and duplicate-service analysis. SCC and explicit forbidden-owner rules are implemented; initial policy has no invented owner rules and reports cycles without rejecting them.
- Companion/service repository invocations and semantic classification of generators/embedded executable templates. Lexical markers remain observations.

The nine ownership records cover only this lane's actual package/test closure. `manifest.py` enforces typed edges and evidence, `headers.py` verifies exact reviewed direct trees, and `extraction_ledger.py` invalidates exceptions on byte hash, owner, expiry or line-bound change. Python imports use AST evidence tokens, not regex guesses. A source record cannot claim artifact ownership. Unknown source ownership also reports missing header and large-review failures.
