# CI integration review

Reviewed by root coordinator on 2026-11-30. This records the current implementation checkpoint, not completed production qualification.

Root read all 838 original lines of `.github/workflows/ci.yml` before editing. Its responsibilities are source quality checks, release automation contract tests, Linux/macOS builds and execution cohorts, Windows native builds/installers, Windows cross-target checks, TypeScript SDK packaging, and setup friction probes. Existing release authorization depends on exact-SHA push runs and independent jobs retaining their failure statuses. Cross-platform jobs share source revision, feature selection and release dependency assumptions.

The new architecture job lives in `.github/workflows/architecture.yml`, rather than adding its implementation to the large CI file. It checks actual changed tracked paths relative to the PR base or push predecessor, retains global metadata failures, and uploads the complete findings. Runs without a comparison base check all tracked paths. The full report explicitly records legacy findings and remains an open production qualification condition. A malformed checker invocation remains an error.

The existing CI orchestration is retained at this checkpoint. Its bounded reason is that extracting existing platform jobs changes required status-check names and release authorization contracts, which require their own exact-SHA validation. Natural later seams are release-automation contract tests and the complete native Windows build/installer job. This assessment expires on 2026-12-07 or the first change to release authorization, required job naming, platform feature selection or platform workflow extraction, whichever occurs first. There is no exemption for the rest of the repository.

Public interfaces are workflow triggers, job names and conclusions, artifact names, source SHA and check-run provenance. CI owns build/test orchestration. Runtime policy, production publishing and command execution remain elsewhere. The direct script/workflow tree is documented in the first comment of each changed workflow.

Validation at this checkpoint: `actionlint .github/workflows/architecture.yml .github/workflows/ci.yml` passed. All eight existing `tests/test_ci_workflow_guards.py` contracts passed. Architecture tooling has 20 passing tests after typed declaration/reference graph fixes. Hosted CI has not run because GitHub DNS is currently unavailable.

Rollback removes the architecture workflow call and its dedicated workflow as one commit. It does not change user data, runtime command routes, credentials, or the preexisting platform checks. A release rollback must preserve exact-SHA authorization and must never treat the complete report's known findings as a clean production gate.

## M0 inventory ledger checkpoint (2026-12-01)

The checker now reads `architecture/inventory-cohorts.json` and compares the generated `architecture/inventory-ledger.json` on every run. On the working tree of 2026-12-01 it covers 4,068 tracked files with 0 unknown-ownership and 0 unknown-classification files. Remaining findings are counted as debt: 3,098 per-file records pending, 3,069 Purpose headers missing and 819 files above 500 lines without an extraction decision. The 8 other findings are unresolved Rust module declarations for files that other lanes have not staged yet. M2 remediation stays open, and the full report still fails.

Full-run measurement on an Apple M5 Max with Python 3.9.6 (`/usr/bin/time -l python3 -m scripts.architecture.check --output ...`): 0.9 to 1.25 s user and 0.3 to 0.6 s system CPU, peak resident set 231 to 258 MB. Wall time was 3.9 to 21.8 s because concurrent Cargo builds contended for the disk. The checker before this change measured 0.77 s user CPU with a 232 to 248 MB peak under the same load. Architecture tooling has 25 tests. 24 pass. The live-package test fails only on those 8 unstaged Rust declarations.
