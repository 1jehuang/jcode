#!/usr/bin/env python3
import copy
import importlib.util
import pathlib
import re
import subprocess
import unittest
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("release_ci", ROOT / "scripts/check_release_ci.py")
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)
SHA = "a" * 40
REPO = "owner/repo"


def run(**changes):
    result = dict(id=100, run_number=10, run_attempt=1, head_sha=SHA,
                  event="push", head_branch="master", path=".github/workflows/ci.yml",
                  status="completed", conclusion="success")
    result.update(changes)
    return result


def jobs(attempt=1):
    return [dict(name=name, status="completed", conclusion="success", run_attempt=attempt)
            for name in gate.MANDATORY_JOBS]


def historical_jobs():
    return [dict(name="Quality Guardrails", status="completed", conclusion="success"), *jobs()]


class FakeAPI:
    def __init__(self, runs=None, detail=None, job_list=None, confirmation=None):
        self.runs = [run()] if runs is None else runs
        self.detail = run() if detail is None else detail
        self.jobs = jobs() if job_list is None else job_list
        self.confirmation = confirmation
        self.calls = []
        self.details = 0

    def __call__(self, endpoint, paginated=False):
        self.calls.append((endpoint, paginated))
        if "/workflows/ci.yml/runs?" in endpoint:
            page = {"workflow_runs": copy.deepcopy(self.runs)}
            return [page] if paginated else page
        if "/jobs?" in endpoint:
            return [{"jobs": copy.deepcopy(self.jobs)}]
        self.details += 1
        return copy.deepcopy(self.confirmation if self.details > 1 and self.confirmation else self.detail)


class ReleaseCITests(unittest.TestCase):
    def authorize(self, api, **kwargs):
        return gate.authorize(REPO, SHA, timeout=0, api=api, emit=lambda _: None, **kwargs)

    def test_historical_push_queries_exact_sha_and_attempt_across_events(self):
        api = FakeAPI()
        self.authorize(api)
        self.assertIn(f"head_sha={SHA}&per_page=100", api.calls[0][0])
        self.assertNotIn('event=', api.calls[0][0])
        self.assertIn("/attempts/1/jobs?", api.calls[2][0])
        self.assertTrue(api.calls[2][1])

    def test_dispatch_must_be_same_repository_main_branch_and_exact_sha(self):
        dispatched = run(event='workflow_dispatch', head_repository={'full_name': REPO})
        self.authorize(FakeAPI(runs=[dispatched], detail=dispatched))
        for changes in (dict(head_branch='feature'), dict(head_sha='b' * 40),
                        dict(event='pull_request'), dict(event='workflow_run')):
            with self.subTest(changes=changes), self.assertRaises(gate.WaitExpired):
                self.authorize(FakeAPI(runs=[dict(dispatched, **changes)]))
        for changes in (dict(head_repository=None), dict(head_repository={'full_name': 'fork/repo'}),
                        dict(path='.github/workflows/ci.yml@main')):
            with self.subTest(changes=changes), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(runs=[dict(dispatched, **changes)]))
        for changes in (dict(event='push'), dict(head_branch='main'), dict(head_repository=None)):
            changed = dict(dispatched, **changes)
            for api in (FakeAPI(runs=[dispatched], detail=changed),
                        FakeAPI(runs=[dispatched], detail=dispatched, confirmation=changed)):
                with self.subTest(changes=changes), self.assertRaises(gate.Rejected):
                    self.authorize(api)

    def test_red_dispatch_supersedes_green_push_and_ignores_newer_pr(self):
        failed = run(id=101, run_number=11, event='workflow_dispatch',
                     head_repository={'full_name': REPO}, conclusion='failure')
        pr = run(id=102, run_number=12, event='pull_request')
        api = FakeAPI(runs=[pr, run(), failed], detail=failed)
        with self.assertRaisesRegex(gate.Rejected, 'CI run 101'):
            self.authorize(api)
        self.assertTrue(api.calls[1][0].endswith('/runs/101'))

    def test_new_dispatch_missing_from_sha_search_blocks_old_green_run(self):
        api = FakeAPI()
        pending = run(id=101, run_number=11, event='workflow_dispatch',
                      head_repository={'full_name': REPO}, status='queued', conclusion=None)

        def delayed_index(endpoint, paginated=False):
            if endpoint.endswith('/workflows/ci.yml/runs?per_page=20'):
                self.assertFalse(paginated)
                return {'workflow_runs': [pending, run()]}
            return api(endpoint, paginated)

        with self.assertRaisesRegex(gate.WaitExpired, 'Newer CI run'):
            self.authorize(delayed_index)
        pending['head_sha'] = 'b' * 40
        self.authorize(delayed_index)

    def advisory_jobs(self, step="Check formatting"):
        items = historical_jobs()
        items[0].update(conclusion="failure", steps=[
            dict(name="Check all targets and all features", status="completed", conclusion="success"),
            dict(name=step, status="completed", conclusion="failure"),
        ])
        return items

    def test_preview_allows_each_explicit_advisory_but_stable_rejects(self):
        for step in gate.PREVIEW_ADVISORY_STEPS:
            with self.subTest(step=step):
                items = self.advisory_jobs(step)
                self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
                with self.assertRaises(gate.Rejected):
                    self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items))

    def test_stable_ignores_lint_and_ratchets_but_not_correctness(self):
        for step in gate.RELEASE_ADVISORY_STEPS:
            with self.subTest(step=step):
                self.authorize(FakeAPI(detail=run(conclusion="failure"),
                                       job_list=self.advisory_jobs(step)), quality=True)
        for step in ("Check all targets and all features", "Enforce Cargo.lock is up to date",
                     "Check module declarations resolve", "new unknown check"):
            with self.subTest(step=step), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(conclusion="failure"),
                                       job_list=self.advisory_jobs(step)), quality=True)
        items = self.advisory_jobs()
        items[1].update(conclusion="failure", steps=[
            dict(name="Run tests", status="completed", conclusion="failure")])
        with self.assertRaises(gate.Rejected):
            self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), quality=True)

    def test_preview_allows_platform_warning_budget_and_format_only(self):
        items = jobs()
        for job in items:
            if job["name"] in gate.PREVIEW_ADVISORY_JOBS:
                step = sorted(gate.PREVIEW_ADVISORY_JOBS[job["name"]])[0]
                job.update(conclusion="failure", steps=[
                    dict(name=step, status="completed", conclusion="failure")])
        items.append(dict(name="Format", status="completed", conclusion="failure", steps=[
            dict(name="Check formatting", status="completed", conclusion="failure")]))
        self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)

    def test_preview_rejects_correctness_and_unknown_failures(self):
        for step in ("Check all targets and all features", "Run clippy with warnings denied",
                     "Enforce Cargo.lock is up to date", "Enforce panic-prone usage ratchet",
                     "Enforce swallowed-error usage ratchet", "new unknown check"):
            with self.subTest(step=step), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(conclusion="failure"),
                                       job_list=self.advisory_jobs(step)), preview=True)
        items = self.advisory_jobs()
        items[1].update(conclusion="failure", steps=[
            dict(name="Run tests", status="completed", conclusion="failure")])
        with self.assertRaises(gate.Rejected):
            self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
        items = self.advisory_jobs() + [dict(name="Security", status="completed", conclusion="failure")]
        with self.assertRaises(gate.Rejected):
            self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)

    def test_preview_accepts_only_named_platform_and_cache_skips(self):
        for name, optional in gate.PREVIEW_OPTIONAL_SKIPS.items():
            with self.subTest(job=name):
                items = historical_jobs()
                job = next(item for item in items if item["name"] == name)
                advisory = sorted(gate.PREVIEW_ADVISORY_JOBS[name])[0]
                job.update(conclusion="failure", steps=[
                    dict(name=advisory, status="completed", conclusion="failure"),
                    *[dict(name=step, status="completed", conclusion="skipped")
                      for step in optional],
                ])
                self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
                with self.assertRaises(gate.Rejected):
                    self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items))
                for step in ("Run tests", "Run clippy with warnings denied", "unknown step"):
                    job["steps"].append(dict(name=step, status="completed", conclusion="skipped"))
                    with self.assertRaises(gate.Rejected):
                        self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
                    job["steps"].pop()

    def test_linux_security_cannot_be_skipped_after_advisory_failure(self):
        items = historical_jobs()
        items[1].update(conclusion="failure", steps=[
            dict(name="Enforce warning budget (Linux, macOS)", status="completed", conclusion="failure"),
            dict(name="Security preflight (Linux)", status="completed", conclusion="skipped"),
        ])
        with self.assertRaises(gate.Rejected):
            self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        self.assertIn("name: Security preflight (Linux)\n        if: ${{ !cancelled() && runner.os == 'Linux' }}", workflow)

    def test_preview_rejects_incomplete_or_malformed_step_evidence(self):
        for evidence in (None, [], [None], [dict(name="Check formatting", status="completed",
                                                conclusion="success")]):
            items = self.advisory_jobs()
            items[0]["steps"] = evidence
            with self.subTest(evidence=evidence), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)
        for state in ("skipped", "cancelled", "timed_out"):
            items = self.advisory_jobs()
            items[0]["steps"].append(dict(name="Run tests", status="completed", conclusion=state))
            with self.subTest(state=state), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(conclusion="failure"), job_list=items), preview=True)

    def test_preview_preserves_run_identity_and_rerun_protection(self):
        with self.assertRaisesRegex(gate.Rejected, "no failed-job evidence"):
            self.authorize(FakeAPI(detail=run(conclusion="failure")), preview=True)
        for changes in (dict(head_sha="b" * 40), dict(event="pull_request"),
                        dict(conclusion="cancelled"), dict(conclusion="timed_out")):
            with self.subTest(changes=changes), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(**changes)), preview=True)
        with self.assertRaises(gate.WaitExpired):
            self.authorize(FakeAPI(confirmation=run(run_attempt=2)), preview=True)

    def test_preview_cli_is_explicit_and_both_preview_gates_use_it(self):
        with patch.object(gate, "authorize") as authorize:
            self.assertEqual(gate.main([SHA, "--repo", REPO, "--preview"]), 0)
            authorize.assert_called_once_with(REPO, SHA, 7200, 30, preview=True)
        workflow = (ROOT / ".github/workflows/preview.yml").read_text()
        self.assertIn('--timeout 10800 --preview', workflow)
        publisher = (ROOT / "scripts/preview_release.py").read_text()
        self.assertIn('authorize(repository, sha, timeout=0, preview=True)', publisher)
        stable = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertNotIn('--preview', stable)
        self.assertNotIn('--advisory', stable)
        self.assertNotIn('--ignore-quality', stable)
        self.assertIn('check_release_ci.py "$TAG_SHA" --repo "$GITHUB_REPOSITORY" --timeout 10800', stable)

    def test_different_sha_branch_or_event_never_authorizes(self):
        for changes in (dict(head_sha="b" * 40), dict(head_branch="feature"), dict(event="pull_request")):
            with self.subTest(changes=changes), self.assertRaises(gate.WaitExpired):
                self.authorize(FakeAPI(runs=[run(**changes)]))

    def test_missing_run_wait_expires(self):
        with self.assertRaisesRegex(gate.WaitExpired, "missing exact-SHA"):
            self.authorize(FakeAPI(runs=[]))

    def test_failed_run_immediately_rejected_without_job_queries(self):
        for conclusion in ("failure", "cancelled", "timed_out", "action_required", "skipped", "neutral", "stale", "error"):
            api = FakeAPI(detail=run(conclusion=conclusion))
            with self.subTest(conclusion=conclusion), self.assertRaises(gate.Rejected):
                self.authorize(api)
            self.assertEqual(len(api.calls), 2)

    def test_pending_run_wait_expires_even_with_green_jobs(self):
        with self.assertRaisesRegex(gate.WaitExpired, "in_progress"):
            self.authorize(FakeAPI(detail=run(status="in_progress", conclusion=None)))

    def test_red_format_fails_fast_even_while_macos_is_queued(self):
        items = historical_jobs() + [dict(name="Format", status="completed", conclusion="failure")]
        items[2].update(status="queued", conclusion=None)
        api = FakeAPI(detail=run(status="queued", conclusion=None), job_list=items)
        with self.assertRaisesRegex(gate.Rejected, "CI run 100: Format.*failure"):
            self.authorize(api)

    def test_extra_jobs_must_also_succeed(self):
        for conclusion in ('skipped', 'neutral', 'cancelled', 'failure'):
            extra = dict(name='New job', status='completed', conclusion=conclusion)
            with self.subTest(conclusion=conclusion), self.assertRaisesRegex(gate.Rejected, 'New job'):
                self.authorize(FakeAPI(job_list=jobs() + [extra]))
        with self.assertRaisesRegex(gate.WaitExpired, 'New job'):
            self.authorize(FakeAPI(job_list=jobs() + [dict(name='New job', status='queued', conclusion=None)]))

    def test_each_mandatory_job_missing_failed_pending(self):
        for index, name in enumerate(gate.MANDATORY_JOBS):
            with self.subTest(name=name, state="missing"), self.assertRaisesRegex(gate.Rejected, "missing mandatory job"):
                self.authorize(FakeAPI(job_list=jobs()[:index] + jobs()[index + 1:]))
            for conclusion in ("failure", "cancelled", "skipped", "neutral", "timed_out"):
                items = jobs()
                items[index]["conclusion"] = conclusion
                with self.subTest(name=name, state=conclusion), self.assertRaises(gate.Rejected):
                    self.authorize(FakeAPI(job_list=items))
            items = jobs()
            items[index].update(status="queued", conclusion=None)
            with self.subTest(name=name, state="pending"), self.assertRaises(gate.WaitExpired):
                self.authorize(FakeAPI(job_list=items))

    def test_pending_run_missing_jobs_still_waits(self):
        with self.assertRaisesRegex(gate.WaitExpired, "missing mandatory job"):
            self.authorize(FakeAPI(detail=run(status="in_progress", conclusion=None), job_list=[]))

    def test_newest_run_never_falls_back_to_older_pass(self):
        api = FakeAPI(runs=[run(), run(id=101, run_number=11, conclusion="failure")],
                      detail=run(id=101, run_number=11, conclusion="failure"))
        with self.assertRaises(gate.Rejected):
            self.authorize(api)
        self.assertTrue(api.calls[1][0].endswith("/runs/101"))

    def test_newest_attempt_not_older_pass(self):
        api = FakeAPI(runs=[run(), run(run_attempt=2)], detail=run(run_attempt=2), job_list=jobs(2))
        self.authorize(api)
        self.assertIn("/attempts/2/jobs?", api.calls[2][0])
        api = FakeAPI(detail=run(run_attempt=2, conclusion="failure"))
        with self.assertRaises(gate.Rejected):
            self.authorize(api)
        with self.assertRaisesRegex(gate.Rejected, "Wrong attempt"):
            self.authorize(FakeAPI(detail=run(run_attempt=2), job_list=jobs(1)))

    def test_rerun_race_cannot_authorize_old_attempt(self):
        with self.assertRaisesRegex(gate.WaitExpired, "attempt changed"):
            self.authorize(FakeAPI(confirmation=run(run_attempt=2)))

    def test_detail_identity_mismatch_fails(self):
        for changes in (dict(head_sha="b" * 40), dict(id=101), dict(path="other.yml"), dict(event="pull_request")):
            with self.subTest(changes=changes), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(detail=run(**changes)))

    def test_documented_jobs_without_attempt_field(self):
        items = jobs()
        for job in items:
            del job["run_attempt"]
            job.update(run_id=100, head_sha=SHA)
        self.authorize(FakeAPI(job_list=items, detail=run(path=".github/workflows/ci.yml@master")))
        for changes in (dict(run_id=101), dict(head_sha="b" * 40)):
            invalid = copy.deepcopy(items)
            invalid[0].update(changes)
            with self.subTest(changes=changes), self.assertRaises(gate.Rejected):
                self.authorize(FakeAPI(job_list=invalid))

    def test_ambiguous_jobs_fail(self):
        with self.assertRaisesRegex(gate.Rejected, "Ambiguous"):
            self.authorize(FakeAPI(job_list=jobs() + [jobs()[0]]))

    def test_malformed_api_fails(self):
        for response in (None, {}, [], [{"workflow_runs": None}], [{"workflow_runs": [None]}]):
            with self.subTest(response=response), self.assertRaises(gate.Rejected):
                self.authorize(Mock(return_value=response))

    def test_api_errors_no_retry_and_no_secret_output(self):
        errors = (OSError("secret"), subprocess.CalledProcessError(1, "gh", stderr="secret"),
                  subprocess.TimeoutExpired("gh", 60))
        for error in errors:
            with self.subTest(error=error), patch.object(gate.subprocess, "run", side_effect=error) as process:
                with self.assertRaises(gate.Rejected) as caught:
                    gate.gh_api("repos/owner/repo/actions/runs")
                self.assertNotIn("secret", str(caught.exception))
                process.assert_called_once()
        with patch.object(gate.subprocess, "run", return_value=Mock(stdout="not json")):
            with self.assertRaises(gate.Rejected):
                gate.gh_api("repos/owner/repo/actions/runs")

    def test_queued_mac_survives_one_unavailable_read_then_rechecks_every_job(self):
        api = FakeAPI(detail=run(status="queued", conclusion=None))
        mac = next(j for j in api.jobs if j["name"] == "Build & Test (macos-latest)")
        mac.update(status="queued", conclusion=None)
        messages, sleeps = [], []

        def read(endpoint, paginated=False):
            if len(sleeps) == 1:
                error = subprocess.CalledProcessError(1, "gh", stderr="connection reset: secret")
                with patch.object(gate.subprocess, "run", side_effect=error):
                    return gate.gh_api(endpoint, paginated)
            if len(sleeps) == 2:
                api.detail, api.jobs = run(), jobs()
            return api(endpoint, paginated)

        gate.authorize(REPO, SHA, timeout=90, api=read, clock=lambda: sum(sleeps),
                       sleep=sleeps.append, emit=messages.append)
        self.assertEqual(sleeps, [30, 30])
        self.assertIn("macos-latest", messages[0])
        self.assertNotIn("secret", str(messages))
        self.assertEqual(sum("/jobs?" in url for url, _ in api.calls), 2)
        self.assertTrue(messages[-1].startswith("AUTHORIZED:"))

    def test_confirmation_outage_cannot_reuse_previous_success(self):
        api = FakeAPI()
        sleeps = []

        def read(endpoint, paginated=False):
            if len(api.calls) == 3 and not sleeps:
                api.detail = run(run_attempt=2, conclusion="failure")
                with patch.object(gate.subprocess, "run", side_effect=subprocess.TimeoutExpired("gh", 60)):
                    return gate.gh_api(endpoint, paginated)
            return api(endpoint, paginated)

        with self.assertRaisesRegex(gate.Rejected, "attempt 2.*failure"):
            gate.authorize(REPO, SHA, timeout=90, api=read, sleep=sleeps.append, emit=lambda _: None)
        self.assertEqual(sleeps, [30])
        self.assertEqual(api.calls[0], api.calls[3])

    def test_read_outage_cannot_roll_back_a_newer_run_or_attempt(self):
        for newest, fail_on in ((run(id=101, run_number=11), '/runs/101'),
                                (run(run_attempt=2), '/attempts/2/jobs')):
            with self.subTest(fail_on=fail_on):
                sleeps = []
                stale = FakeAPI()
                fresh = FakeAPI(runs=[newest], detail=newest)

                def read(endpoint, paginated=False):
                    if sleeps:
                        return stale(endpoint, paginated)
                    if fail_on in endpoint:
                        raise gate.ReadUnavailable('offline')
                    return fresh(endpoint, paginated)

                with self.assertRaisesRegex(gate.Rejected, 'older'):
                    gate.authorize(REPO, SHA, timeout=90, api=read, clock=lambda: sum(sleeps),
                                   sleep=sleeps.append, emit=lambda _: None)
                self.assertEqual(sleeps, [30])

    def test_wait_never_polls_at_deadline_or_authorizes_late_confirmation(self):
        elapsed = []
        api = FakeAPI()

        def read(endpoint, paginated=False):
            if not elapsed:
                raise gate.ReadUnavailable('offline')
            return api(endpoint, paginated)

        with self.assertRaises(gate.WaitExpired):
            gate.authorize(REPO, SHA, timeout=15, api=read, clock=lambda: sum(elapsed),
                           sleep=elapsed.append, emit=lambda _: None)
        self.assertEqual(api.calls, [])

        def late_confirmation(endpoint, paginated=False):
            response = api(endpoint, paginated)
            if api.details == 2:
                elapsed.append(16)
            return response

        with self.assertRaises(gate.WaitExpired):
            gate.authorize(REPO, SHA, timeout=15, api=late_confirmation, clock=lambda: sum(elapsed),
                           sleep=self.fail, emit=lambda _: None)

    def test_read_outages_are_bounded_and_never_relax_the_immediate_tag_gate(self):
        for timeout, error, attempts in (
                (600, subprocess.TimeoutExpired("gh", 60), 5),
                (0, subprocess.TimeoutExpired("gh", 60), 1),
                (600, subprocess.CalledProcessError(1, "gh", stderr="denied (HTTP 403)"), 1),
                (600, FileNotFoundError("gh"), 1)):
            with self.subTest(error=error, timeout=timeout), patch.object(
                    gate.subprocess, "run", side_effect=error) as process:
                sleeps = []
                with self.assertRaises(gate.Rejected):
                    gate.authorize(REPO, SHA, timeout=timeout, clock=lambda: sum(sleeps),
                                   sleep=sleeps.append, emit=lambda _: None)
                self.assertEqual(process.call_count, attempts)
        with patch.object(gate.subprocess, "run", return_value=Mock(stdout="invalid")) as process:
            with self.assertRaises(gate.Rejected):
                gate.authorize(REPO, SHA, timeout=600, sleep=self.fail, emit=lambda _: None)
            process.assert_called_once()

    def test_recovered_read_resets_failure_streak_but_never_extends_deadline(self):
        sleeps = []
        pending = FakeAPI(detail=run(status="queued", conclusion=None))

        def read(endpoint, paginated=False):
            if len(sleeps) != 4:
                raise gate.ReadUnavailable("offline")
            return pending(endpoint, paginated)

        with self.assertRaisesRegex(gate.WaitExpired, "offline"):
            gate.authorize(REPO, SHA, timeout=161, api=read, clock=lambda: sum(sleeps),
                           sleep=sleeps.append, emit=lambda _: None)
        self.assertEqual(sleeps, [30] * 5 + [11])

    def test_process_fixed_gh_inherits_environment(self):
        with patch.object(gate.subprocess, "run", return_value=Mock(stdout='[{"jobs": []}]')) as process:
            gate.gh_api("repos/owner/repo/actions/runs/1/jobs", paginated=True)
        args, kwargs = process.call_args
        self.assertEqual(args[0], ["gh", "api", "repos/owner/repo/actions/runs/1/jobs", "--paginate", "--slurp"])
        self.assertNotIn("env", kwargs)
        self.assertNotIn("shell", kwargs)
        self.assertEqual(kwargs["timeout"], 60)

    def test_bounded_wait_clamps_last_sleep(self):
        now = [0]
        sleeps = []
        def sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds
        with self.assertRaises(gate.WaitExpired):
            gate.authorize(REPO, SHA, timeout=5, poll_interval=3, api=FakeAPI(runs=[]),
                           clock=lambda: now[0], sleep=sleep, emit=lambda _: None)
        self.assertEqual(sleeps, [3, 2])

    def test_pending_can_become_success(self):
        api = FakeAPI(runs=[])
        def sleep(_):
            api.runs = [run()]
        gate.authorize(REPO, SHA, timeout=1, poll_interval=0, api=api,
                       sleep=sleep, clock=lambda: 0, emit=lambda _: None)

    def test_inputs_and_cli_exit_statuses(self):
        for repo in ("../repo", "owner/repo?token=x", "owner/repo/more", "-owner/repo"):
            with self.subTest(repo=repo), self.assertRaises(ValueError):
                gate.validate_inputs(repo, SHA, 0, 0)
        for sha in ("a" * 39, "g" * 40, "main", SHA + "\n"):
            with self.subTest(sha=sha), self.assertRaises(ValueError):
                gate.validate_inputs(REPO, sha, 0, 0)
        for value in (-1, float("inf"), float("nan")):
            for timeout, interval in ((value, 0), (0, value)):
                with self.assertRaises(ValueError):
                    gate.validate_inputs(REPO, SHA, timeout, interval)
        gate.validate_inputs(REPO, SHA.upper(), 0, 0)
        argv = ["--repository", REPO, "--sha", SHA]
        for error, code in ((gate.Rejected("failure"), 1), (gate.WaitExpired("pending"), 2), (ValueError("input"), 2)):
            with patch.object(gate, "authorize", side_effect=error), patch("sys.stderr"):
                self.assertEqual(gate.main(argv), code)
        with patch.object(gate, "authorize"):
            self.assertEqual(gate.main(argv), 0)

    def test_wired_release_cli(self):
        with patch.object(gate, "authorize") as authorize:
            self.assertEqual(gate.main([SHA, "--repo", REPO, "--timeout", "10800"]), 0)
            authorize.assert_called_once_with(REPO, SHA, 10800, 30)
        for argv in (["--repo", REPO], [SHA, "--sha", SHA, "--repo", REPO]):
            with patch("sys.stderr"), self.assertRaises(SystemExit) as caught:
                gate.main(argv)
            self.assertEqual(caught.exception.code, 2)

    def test_job_names_match_actual_workflow(self):
        workflow = (ROOT / ".github/workflows/ci.yml").read_text()
        names = re.findall(r'^    name: (.+)$', workflow, re.M)
        names.remove('Build & Test (${{ matrix.os }})')
        runners = re.search(r'^        os: \[(.+)\]$', workflow, re.M).group(1)
        names.extend(f'Build & Test ({os.strip()})' for os in runners.split(','))
        self.assertCountEqual(names, gate.MANDATORY_JOBS)
        self.assertNotIn('Quality Guardrails', names)


if __name__ == "__main__":
    unittest.main()
