# CI integration review

Reviewed by root coordinator on 2026-11-30. This records the current implementation checkpoint, not completed production qualification.

Root read all 838 original lines of `.github/workflows/ci.yml` before editing. Its responsibilities are source quality checks, release automation contract tests, Linux/macOS builds and execution cohorts, Windows native builds/installers, Windows cross-target checks, TypeScript SDK packaging, and setup friction probes. Existing release authorization depends on exact-SHA push runs and independent jobs retaining their failure statuses. Cross-platform jobs share source revision, feature selection and release dependency assumptions.

The new architecture job lives in `.github/workflows/architecture.yml`, rather than adding its implementation to the large CI file. It checks actual changed tracked paths relative to the PR base or push predecessor, retains global metadata failures, and uploads the complete findings. Runs without a comparison base check all tracked paths. The full report explicitly records legacy findings and remains an open production qualification condition. A malformed checker invocation remains an error.

The existing CI orchestration is retained at this checkpoint. Its bounded reason is that extracting existing platform jobs changes required status-check names and release authorization contracts, which require their own exact-SHA validation. Natural later seams are release-automation contract tests and the complete native Windows build/installer job. This assessment expires on 2026-12-07 or the first change to release authorization, required job naming, platform feature selection or platform workflow extraction, whichever occurs first. There is no exemption for the rest of the repository.

Public interfaces are workflow triggers, job names and conclusions, artifact names, source SHA and check-run provenance. CI owns build/test orchestration. Runtime policy, production publishing and command execution remain elsewhere. The direct script/workflow tree is documented in the first comment of each changed workflow.

Validation at this checkpoint: `actionlint .github/workflows/architecture.yml .github/workflows/ci.yml` passed. All eight existing `tests/test_ci_workflow_guards.py` contracts passed. Architecture tooling has 20 passing tests after typed declaration/reference graph fixes. Hosted CI has not run because GitHub DNS is currently unavailable.

Rollback removes the architecture workflow call and its dedicated workflow as one commit. It does not change user data, runtime command routes, credentials, or the preexisting platform checks. A release rollback must preserve exact-SHA authorization and must never treat the complete report's known findings as a clean production gate.
