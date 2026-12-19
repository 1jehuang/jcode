#!/usr/bin/env python3
"""Authorize releases using exact-commit main-branch CI.

Stable releases require successful CI. Explicit --preview mode tolerates only
named formatting, warning-budget, size and dependency-hygiene step failures.
It still requires all other steps and jobs to succeed, including Clippy, tests,
safety ratchets and lockfile checks. Missing evidence is never a waiver.

Requires gh on PATH and an inherited GH_TOKEN with Actions read permission.
Exit 0: authorized, 1: rejected/API error, 2: wait expired or invalid CLI input.
This gate deliberately does not authorize historical-tag recovery releases.
"""
import argparse
import json
import math
import re
import subprocess
import sys
import time

MANDATORY_JOBS = (
    "Quality Guardrails",
    "Build & Test (ubuntu-latest)",
    "Build & Test (macos-latest)",
    "Build & Test (windows-latest)",
    "Windows ARM64 Release Configuration",
    "Linux Release Build",
)
PENDING = {"queued", "in_progress", "waiting", "pending", "requested"}
# Keep historical push evidence for releases prepared before CI went on demand.
SOURCE_EVENTS = {"push", "workflow_dispatch"}
MAX_READ_FAILURES = 5

# Preview-only maintenance debt. Compilation, Clippy, lockfile consistency,
# safety ratchets, SDK parity and tests deliberately remain release-blocking.
PREVIEW_ADVISORY_STEPS = frozenset({
    "Check formatting",
    "Enforce warning budget",
    "Enforce oversized-file ratchet",
    "Enforce oversized-test ratchet",
    "Enforce wildcard re-export ratchet",
    "Enforce no unused dependencies",
})
PREVIEW_ADVISORY_JOBS = {
    "Quality Guardrails": PREVIEW_ADVISORY_STEPS,
    "Format": frozenset({"Check formatting"}),
    "Build & Test (ubuntu-latest)": frozenset({"Enforce warning budget (Linux, macOS)"}),
    "Build & Test (macos-latest)": frozenset({"Enforce warning budget (Linux, macOS)"}),
}

# Stable releases ignore lint and maintenance ratchets by maintainer decision:
# otherwise unrelated debt on master blocks every automatic patch forever.
# Compilation, lockfile, module resolution, SDK parity, tests and builds still block.
RELEASE_ADVISORY_STEPS = PREVIEW_ADVISORY_STEPS | {
    "Run clippy with warnings denied",
    "Warning budget gate contract tests",
    "Enforce panic-prone usage ratchet",
    "Enforce unsafe-outside-jcode-sys ratchet",
    "Enforce swallowed-error usage ratchet",
    "Enforce crate dependency boundaries",
}
RELEASE_ADVISORY_JOBS = {**PREVIEW_ADVISORY_JOBS, "Quality Guardrails": RELEASE_ADVISORY_STEPS}

# A failed advisory job still contains platform-inapplicable steps and a cache
# save that GitHub skips on failure. Neither is missing correctness evidence.
# All other skipped steps, including tests and security checks, remain fatal.
PREVIEW_OPTIONAL_SKIPS = {
    "Quality Guardrails": frozenset({"Post Run Swatinem/rust-cache@v2"}),
    "Build & Test (ubuntu-latest)": frozenset({
        "Build macOS release",
        "Check PowerShell script syntax (Windows)",
        "Post Run Swatinem/rust-cache@v2",
    }),
    "Build & Test (macos-latest)": frozenset({
        "Install mold linker (Linux)",
        "Run automatic model discovery regressions (Linux only)",
        "Run embedding numeric-stability cohort (Linux only)",
        "Run TUI library tests (Linux only)",
        "Check PowerShell script syntax (Windows)",
        "Security preflight (Linux)",
        "Post Run Swatinem/rust-cache@v2",
    }),
}


def preview_job_status(job, label, advisory=PREVIEW_ADVISORY_JOBS):
    if (job.get("name") not in advisory
            or job.get("status") != "completed" or job.get("conclusion") != "failure"):
        return status_reason(job, label)
    steps = job.get("steps")
    if not isinstance(steps, list) or not steps:
        raise Rejected(f"{label} lacks step evidence for advisory failures")
    failures = []
    for step in steps:
        if not isinstance(step, dict):
            raise Rejected(f"{label} has malformed step evidence")
        if (step.get("status") == "completed" and step.get("conclusion") == "skipped"
                and step.get("name") in PREVIEW_OPTIONAL_SKIPS.get(job["name"], ())):
            continue
        if (step.get("status") == "completed" and step.get("conclusion") == "failure"
                and step.get("name") in advisory[job["name"]]):
            failures.append(step["name"])
        else:
            # Correctness skips, cancellations and timeouts are not waivers.
            reason = status_reason(step, f"{label}: {step.get('name')}")
            if reason:
                raise Rejected(f"{label} has incomplete step evidence")
    if not failures:
        raise Rejected(f"{label} failed without an allowlisted advisory failure")
    print(f"ADVISORY (ignored): {label}: {', '.join(failures)}")
    return None


def preview_run_status(run, label):
    # Job evidence below must account for the failed workflow before authorizing.
    if run.get("status") == "completed" and run.get("conclusion") == "failure":
        return None
    return status_reason(run, label)


class Rejected(RuntimeError):
    """CI or its API response cannot authorize a release."""


class ReadUnavailable(Rejected):
    """A timed wait may start a new poll, never reuse a partial response."""


class WaitExpired(RuntimeError):
    """Required CI evidence was not available within the wait budget."""


def validate_inputs(repository, sha, timeout, poll_interval):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", repository):
        raise ValueError("repository must be OWNER/REPO")
    if not re.fullmatch(r"[0-9a-fA-F]{40}", sha):
        raise ValueError("SHA must be a full 40-character hexadecimal commit SHA")
    for name, value in (("timeout", timeout), ("poll interval", poll_interval)):
        if not math.isfinite(value) or value < 0:
            raise ValueError(f"{name} must be finite and nonnegative")


def gh_api(endpoint, paginated=False, request_timeout=60):
    command = ["gh", "api", endpoint]
    if paginated:
        command += ["--paginate", "--slurp"]
    try:
        result = subprocess.run(command, check=True, capture_output=True,
                                text=True, timeout=request_timeout)
        return json.loads(result.stdout)
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError) as exc:
        # Do not echo stderr, which may contain authentication information.
        unavailable = isinstance(exc, subprocess.TimeoutExpired) or (
            isinstance(exc, subprocess.CalledProcessError) and exc.returncode == 1
            and not re.search(r"\bHTTP 4\d\d\b", exc.stderr or ""))
        error = ReadUnavailable if unavailable else Rejected
        raise error(f"GitHub API error ({type(exc).__name__})") from exc


def page_objects(page, key):
    if not isinstance(page, dict) or not isinstance(page.get(key), list):
        raise Rejected(f"Malformed API {key} response")
    if not all(isinstance(item, dict) for item in page[key]):
        raise Rejected(f"Malformed API {key} item")
    return page[key]


def objects(api, endpoint, key):
    pages = api(endpoint, paginated=True)
    if not isinstance(pages, list) or not pages:
        raise Rejected("Malformed paginated API response")
    return [item for page in pages for item in page_objects(page, key)]


def run_identity(run, repository, sha):
    branch = run.get("head_branch")
    if (run.get("head_sha", "").lower() != sha or run.get("event") not in SOURCE_EVENTS
            or branch not in {"main", "master"}
            or run.get("path") not in {".github/workflows/ci.yml", f".github/workflows/ci.yml@{branch}"}):
        raise Rejected("CI run identity does not match exact SHA/main-branch ci.yml")
    if run["event"] == "workflow_dispatch":
        source = run.get("head_repository")
        if not isinstance(source, dict) or source.get("full_name") != repository:
            raise Rejected("CI dispatch does not match the source repository")
    for field in ("id", "run_number", "run_attempt"):
        if type(run.get(field)) is not int or run[field] < 1:
            raise Rejected(f"Invalid CI run {field}")


def status_reason(item, label):
    status, conclusion = item.get("status"), item.get("conclusion")
    if conclusion not in (None, "success"):
        raise Rejected(f"{label} has non-success conclusion: {conclusion}")
    if status == "completed":
        if conclusion != "success":
            raise Rejected(f"{label} completed without success")
        return None
    if status in PENDING and conclusion is None:
        return f"{label} is {status}"
    raise Rejected(f"{label} has invalid status/conclusion")


def run_order(run):
    return run["run_number"], run["id"], run["run_attempt"]


def latest_source_run(repository, sha, api, *, recent=False):
    # Use one ordered set across event types. A newer failed dispatch must
    # never fall back to an older green push (or vice versa).
    endpoint = f"repos/{repository}/actions/workflows/ci.yml/runs"
    if recent:
        # The head_sha search index missed a queued dispatch for over a minute
        # while the workflow feed already showed it. Never paginate that feed.
        runs = page_objects(api(f"{endpoint}?per_page=20"), "workflow_runs")
    else:
        runs = objects(api, f"{endpoint}?head_sha={sha}&per_page=100", "workflow_runs")
    candidates = [run for run in runs if run.get("head_sha", "").lower() == sha
                  and run.get("event") in SOURCE_EVENTS and run.get("head_branch") in {"main", "master"}]
    for run in candidates:
        run_identity(run, repository, sha)
    return max(candidates, key=run_order, default=None)


def check_once(repository, sha, api, preview=False, *, quality=False, observe=lambda _: None):
    advisory = RELEASE_ADVISORY_JOBS if quality else PREVIEW_ADVISORY_JOBS
    preview = preview or quality
    base = f"repos/{repository}/actions"
    latest = latest_source_run(repository, sha, api)
    if latest is None:
        return "missing exact-SHA main-branch CI run"
    observe(latest)
    run = api(f"{base}/runs/{latest['id']}")
    if not isinstance(run, dict):
        raise Rejected("Malformed CI run response")
    run_identity(run, repository, sha)
    if (run["id"] != latest["id"] or run["run_number"] != latest["run_number"]
            or run["event"] != latest["event"] or run["head_branch"] != latest["head_branch"]
            or run["run_attempt"] < latest["run_attempt"]):
        raise Rejected("CI run detail does not match latest run/attempt")
    observe(run)
    run_status = preview_run_status if preview else status_reason
    reason = run_status(run, f"CI run {run['id']} attempt {run['run_attempt']}")
    jobs = objects(api, f"{base}/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100", "jobs")
    pending = []
    for name in MANDATORY_JOBS:
        matches = [job for job in jobs if job.get("name") == name]
        if not matches:
            if run["status"] == "completed":
                raise Rejected(f"Completed CI run missing mandatory job: {name}")
            pending.append(f"missing mandatory job: {name}")
            continue
        if len(matches) != 1:
            raise Rejected(f"Ambiguous mandatory job: {name}")
        job = matches[0]
        # The attempt-specific endpoint is authoritative. GitHub's documented
        # job schema does not require run_attempt, but reject contradictions.
        if "run_attempt" in job and job["run_attempt"] != run["run_attempt"]:
            raise Rejected(f"Wrong attempt for mandatory job: {name}")
        if (("run_id" in job and job["run_id"] != run["id"])
                or ("head_sha" in job and job["head_sha"] != sha)):
            raise Rejected(f"Wrong run/SHA for mandatory job: {name}")
        job_reason = preview_job_status(job, name, advisory) if preview else status_reason(job, name)
        if job_reason:
            pending.append(job_reason)
    if not preview:
        # A red Format or SDK job already rules out success, even when the
        # workflow still says queued because macOS has not started. Do not
        # waste the remaining platform build time before reporting the failure.
        for job in jobs:
            if (job.get("name") not in MANDATORY_JOBS
                    and job.get("conclusion") not in (None, "success", "skipped", "neutral")):
                raise Rejected(f"CI run {run['id']}: {job.get('name')} concluded {job.get('conclusion')}")
    if preview:
        if run.get("conclusion") == "failure" and not any(
                job.get("conclusion") == "failure" for job in jobs):
            raise Rejected("Failed CI run has no failed-job evidence")
        # Do not hide unrelated workflow failures behind an advisory quality job.
        for job in jobs:
            if job.get("name") not in MANDATORY_JOBS:
                job_reason = preview_job_status(job, job.get("name", "unnamed job"), advisory)
                if job_reason:
                    pending.append(job_reason)
    if reason or pending:
        return "; ".join(([reason] if reason else []) + pending)
    # A concurrent rerun must not allow stale attempt success to authorize.
    current = api(f"{base}/runs/{run['id']}")
    if not isinstance(current, dict):
        raise Rejected("Malformed CI run confirmation")
    run_identity(current, repository, sha)
    if (current["id"] != run["id"] or current["run_number"] != run["run_number"]
            or current["event"] != run["event"] or current["head_branch"] != run["head_branch"]):
        raise Rejected("CI run changed identity")
    observe(current)
    confirmation = run_status(current, "CI run confirmation")
    if current["run_attempt"] != run["run_attempt"]:
        return "CI run attempt changed during verification"
    # A fresh dispatch has a different ID, so checking just the old run's
    # attempt would allow it to authorize while a newer run is pending.
    recent = latest_source_run(repository, sha, api, recent=True)
    if recent and run_order(recent) > run_order(current):
        observe(recent)
        return "Newer CI run or attempt appeared during verification"
    return confirmation


def authorize(repository, sha, timeout=7200, poll_interval=30, api=gh_api,
              clock=time.monotonic, sleep=time.sleep, emit=print, preview=False, quality=False):
    validate_inputs(repository, sha, timeout, poll_interval)
    sha = sha.lower()
    deadline = clock() + timeout
    failures = 0
    newest = None

    def observe(run):
        # Remember identity, never success. If the next request fails, a
        # subsequent poll must not authorize a previously superseded run.
        nonlocal newest
        key = run_order(run)
        if newest is not None and key < newest:
            raise Rejected("CI returned an older run or attempt while waiting")
        newest = key

    reason = "no CI evidence yet"
    while not timeout or clock() < deadline:
        try:
            reason = check_once(repository, sha, api, preview=preview, quality=quality, observe=observe)
        except ReadUnavailable as exc:
            # Only repeat reads. In particular, the final --timeout 0 gate in
            # quick-release.sh still rejects every API error immediately.
            failures += 1
            if not timeout or failures >= MAX_READ_FAILURES:
                raise
            reason = f"{exc}, retrying full CI check ({failures}/{MAX_READ_FAILURES})"
        else:
            failures = 0
        remaining = deadline - clock()
        if reason is None:
            if timeout and remaining <= 0:
                raise WaitExpired("WAIT EXPIRED: CI confirmation arrived too late")
            policy = "preview policy satisfied" if preview else "mandatory jobs succeeded"
            emit(f"AUTHORIZED: exact-SHA main-branch CI and {policy} for {sha}")
            return
        if remaining <= 0:
            break
        emit(f"WAITING: {reason}")
        sleep(min(poll_interval, remaining))
    raise WaitExpired(f"WAIT EXPIRED: {reason}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag_sha", nargs="?", help="full tag commit SHA")
    parser.add_argument("--repository", "--repo", dest="repository", required=True)
    parser.add_argument("--sha", help="full tag commit SHA (alternative to positional SHA)")
    parser.add_argument("--timeout", type=float, default=7200)
    parser.add_argument("--poll-interval", type=float, default=30)
    parser.add_argument("--preview", action="store_true",
                        help="Allow explicitly named maintenance failures for previews only")
    parser.add_argument("--ignore-quality", action="store_true",
                        help="Stable releases: ignore lint and maintenance ratchet failures")
    parser.add_argument("--advisory", action="store_true",
                        help="Report CI problems but never block (stable release policy)")
    args = parser.parse_args(argv)
    if bool(args.sha) == bool(args.tag_sha):
        parser.error("provide exactly one positional SHA or --sha")
    try:
        options = {"preview": True} if args.preview else {}
        if args.ignore_quality:
            options["quality"] = True
        authorize(args.repository, args.sha or args.tag_sha, args.timeout, args.poll_interval, **options)
    except (ValueError, WaitExpired, Rejected) as exc:
        if args.advisory and not isinstance(exc, ValueError):
            print(f"WARNING (CI advisory, not blocking): {exc}", file=sys.stderr)
            return 0
        if isinstance(exc, Rejected):
            print(f"REJECTED: {exc}", file=sys.stderr)
            return 1
        print(str(exc), file=sys.stderr)
        return 2
    except Rejected as exc:
        print(f"REJECTED: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
