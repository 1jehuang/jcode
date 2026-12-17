#!/usr/bin/env python3
import copy
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("verifier", ROOT / "scripts/verify_public_release.py")
verifier = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verifier)
TAG = "v0.98.1"
SHA = "a" * 40


def metadata():
    return {"tag_name": TAG, "draft": False, "prerelease": False,
            "assets": [{"name": name, "size": 1, "state": "uploaded"}
                       for name in sorted(verifier.REQUIRED)]}


class PublicReleaseTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir=os.environ.get("JCODE_SCRATCH_DIR"))
        self.addCleanup(self.temp.cleanup)
        self.directory = Path(self.temp.name)
        self.names = verifier.verify_metadata(metadata(), TAG)
        for name in self.names - {"SHA256SUMS"}:
            (self.directory / name).write_bytes(b"fixture")
        (self.directory / "release-provenance.json").write_text(json.dumps({
            "tag": TAG, "tag_commit": SHA, "repair": "none",
            "eligibility_policy": "exact-sha-main-ci"}))
        self.write_checksums()

    def write_checksums(self):
        (self.directory / "SHA256SUMS").write_text("".join(
            f"{hashlib.sha256((self.directory / name).read_bytes()).hexdigest()}  {name}\n"
            for name in sorted(self.names - {"SHA256SUMS"})))

    def verify(self):
        verifier.verify_downloads(self.directory, self.names, TAG, SHA)

    def files(self):
        return {name: (self.directory / name).read_bytes() for name in self.names}

    def run_cli(self, snapshots, downloads, *options):
        self.stages = []

        def download(cmd, check):
            stage = Path(cmd[cmd.index("--dir") + 1])
            self.assertFalse(any(stage.iterdir()))
            self.assertFalse(any(p.exists() for p in self.stages))
            files = downloads[len(self.stages)]
            self.stages.append(stage)
            for name, content in files.items():
                (stage / name).write_bytes(content)
            return verifier.subprocess.CompletedProcess(cmd, 0 if files else 1)

        with (mock.patch("sys.argv", ["verify", TAG, "--sha", SHA, *options]),
              mock.patch.object(verifier, "fetch_release_metadata", side_effect=snapshots),
              mock.patch.object(verifier.subprocess, "run", side_effect=download),
              mock.patch.object(verifier.time, "sleep"), mock.patch("builtins.print")):
            verifier.main()
        self.assertEqual(len(self.stages), len(downloads))
        self.assertFalse(any(p.exists() for p in self.stages))

    def test_download_ahead_of_metadata_restarts_cleanly_and_keeps_only_verified_files(self):
        early, final = metadata(), metadata()
        early["assets"] = [a for a in early["assets"] if a["name"] != verifier.FREEBSD]
        destination = self.directory / "kept"
        files = self.files()
        # Both API reads still lag gh's download of FreeBSD and the new manifest.
        self.run_cli([early, early, final, final], [files, files],
                     "--allow-missing", "freebsd-x86_64", "--directory", str(destination))
        self.assertEqual({p.name: p.read_bytes() for p in destination.iterdir()}, files)
        with self.assertRaises(FileExistsError):
            self.run_cli([], [], "--directory", str(destination))

    def test_replaced_manifest_with_same_name_retries_even_if_download_failed(self):
        previous, current = metadata(), metadata()
        next(a for a in previous["assets"] if a["name"] == "SHA256SUMS")["id"] = 42
        for first in (self.files(), {}):
            with self.subTest(download_failed=not first):
                self.run_cli([previous, current, current, current], [first, self.files()])

    def test_manifest_lag_must_converge_for_final_verification(self):
        stale = self.files()
        stale["SHA256SUMS"] = b"".join(line for line in stale["SHA256SUMS"].splitlines(True)
                                       if verifier.FREEBSD.encode() not in line)
        self.run_cli([metadata()] * 4, [stale, self.files()])
        with self.assertRaisesRegex(ValueError, "exactly"):
            self.run_cli([metadata()] * (2 * verifier.ATTEMPTS), [stale] * verifier.ATTEMPTS)
        self.assertEqual(len(self.stages), verifier.ATTEMPTS)
        self.assertFalse(any(p.exists() for p in self.stages))
        destination = self.directory / "pending"
        self.run_cli([metadata()] * 2, [stale], "--allow-missing", "freebsd-x86_64",
                     "--directory", str(destination))
        self.assertEqual({p.name for p in destination.iterdir()}, self.names - {verifier.FREEBSD})

    def test_missing_freebsd_or_manifest_never_passes_final_verification(self):
        for name in (verifier.FREEBSD, "SHA256SUMS"):
            with self.subTest(name=name):
                incomplete = metadata()
                incomplete["assets"] = [a for a in incomplete["assets"] if a["name"] != name]
                self.run_cli([incomplete, metadata(), metadata()], [self.files()])
                with self.assertRaisesRegex(ValueError, "Missing required"):
                    self.run_cli([incomplete] * verifier.ATTEMPTS, [])

    def test_stable_corruption_or_unlisted_download_fails_without_retry(self):
        files = self.files()
        (self.directory / "release-provenance.json").write_text("{}")
        self.write_checksums()
        for message, bad in (("Checksum mismatch", {**files, verifier.FREEBSD: b"bad"}),
                             ("provenance", self.files()),
                             ("unexpected file", {**files, "unlisted": b"bad"})):
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                self.run_cli([metadata()] * 2, [bad], "--allow-missing", "freebsd-x86_64")
        with self.assertRaises(verifier.subprocess.CalledProcessError):
            self.run_cli([metadata()] * 2, [{}])

    def test_complete_release_passes(self):
        self.verify()

    def test_async_platform_may_be_pending_but_core_may_not(self):
        data = metadata()
        data["assets"] = [a for a in data["assets"] if a["name"] != "jcode-freebsd-x86_64.tar.gz"]
        with self.assertRaisesRegex(ValueError, "Missing required"):
            verifier.verify_metadata(data, TAG)
        verifier.verify_metadata(data, TAG, allow_missing=["freebsd-x86_64"])
        data["assets"] = [a for a in data["assets"] if a["name"] != "jcode-linux-x86_64.tar.gz"]
        with self.assertRaisesRegex(ValueError, "Missing required"):
            verifier.verify_metadata(data, TAG, allow_missing=["freebsd-x86_64"])
        with self.assertRaises(ValueError):
            verifier.required_assets(["bogus"])

    def test_late_async_asset_without_checksum_is_tolerated_only_when_pending(self):
        late = "jcode-freebsd-x86_64.tar.gz"
        self.names = self.names - {late}
        self.write_checksums()
        self.names = self.names | {late}
        with self.assertRaisesRegex(ValueError, "exactly"):
            self.verify()
        verifier.verify_downloads(self.directory, self.names, TAG, SHA, ["freebsd-x86_64"])
        self.names = self.names - {"jcode-linux-x86_64.tar.gz"}
        self.write_checksums()
        self.names = self.names | {"jcode-linux-x86_64.tar.gz"}
        with self.assertRaisesRegex(ValueError, "exactly"):
            verifier.verify_downloads(self.directory, self.names, TAG, SHA, ["freebsd-x86_64"])

    def test_draft_validation_is_explicit_and_still_checks_assets(self):
        data = metadata()
        data["draft"] = True
        with self.assertRaises(ValueError):
            verifier.verify_metadata(data, TAG)
        self.assertEqual(verifier.verify_metadata(data, TAG, allow_draft=True), self.names)
        data["assets"].pop()
        with self.assertRaisesRegex(ValueError, "Missing required"):
            verifier.verify_metadata(data, TAG, allow_draft=True)
        for value in (None, 0, "true"):
            data = metadata()
            data["draft"] = value
            with self.assertRaises(ValueError):
                verifier.verify_metadata(data, TAG, allow_draft=True)

    def test_workflow_verifies_before_announcements_and_package_updates(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        publish = workflow.index("      - name: Publish completed release")
        verify = workflow.index("      - name: Verify public assets and exact source provenance")
        announce = workflow.index("      - name: Queue Discord release announcement")
        packages = workflow.index("      - name: Update Homebrew formula")
        staged = workflow.index("      - name: Verify staged assets before publication")
        self.assertLess(staged, publish)
        staged_step = workflow[staged:publish]
        self.assertIn('--allow-draft', staged_step)
        self.assertIn('--sha "$TAG_SHA"', staged_step)
        self.assertNotIn("continue-on-error", staged_step)
        self.assertLess(publish, verify)
        self.assertLess(verify, announce)
        self.assertLess(verify, packages)
        step = workflow[verify:announce]
        self.assertNotIn("continue-on-error", step)
        self.assertNotIn("--allow-draft", step)
        self.assertIn('--sha "$TAG_SHA"', step)
        self.assertIn('git show "$WORKFLOW_SHA:scripts/verify_public_release.py"', step)
        self.assertIn("Smoke test public Linux installer in an isolated home", step)
        self.assertIn('HOME="$install_home"', step)
        self.assertIn('JCODE_VERSION="$RELEASE_TAG"', step)
        self.assertIn("JCODE_SKIP_SERVER_RELOAD=1 JCODE_NO_TELEMETRY=1", step)
        self.assertIn('"$install_home/.local/bin/jcode" --version', step)

    def test_incomplete_metadata_rejected(self):
        for field, value in (("draft", True), ("prerelease", True), ("tag_name", "v0.98.0")):
            with self.subTest(field=field):
                data = metadata()
                data[field] = value
                with self.assertRaises(ValueError):
                    verifier.verify_metadata(data, TAG)
        data = metadata()
        data["assets"].pop()
        with self.assertRaises(ValueError):
            verifier.verify_metadata(data, TAG)

    def test_invalid_asset_metadata_rejected(self):
        for field, value in (("name", "../unsafe"), ("name", "..\\unsafe"),
                             ("size", 0), ("size", True), ("state", "new")):
            with self.subTest(field=field, value=value):
                data = metadata()
                data["assets"][0][field] = value
                with self.assertRaises(ValueError):
                    verifier.verify_metadata(data, TAG)
        data = metadata()
        data["assets"].append(copy.deepcopy(data["assets"][0]))
        with self.assertRaises(ValueError):
            verifier.verify_metadata(data, TAG)

    def test_corrupted_asset_rejected(self):
        (self.directory / "jcode-linux-x86_64.tar.gz").write_bytes(b"corrupted")
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            self.verify()

    def test_checksum_coverage_and_format_rejected(self):
        path = self.directory / "SHA256SUMS"
        original = path.read_text()
        for content in ("", original.splitlines()[0] + "\n", original + original.splitlines()[0] + "\n",
                        original + "a" * 64 + "  SHA256SUMS\n",
                        original + "a" * 64 + "  ../unsafe\n", original + "invalid\n"):
            with self.subTest(content=content[:80]):
                path.write_text(content)
                with self.assertRaises(ValueError):
                    self.verify()

    def test_missing_and_symlinked_download_rejected(self):
        path = self.directory / "jcode-linux-x86_64.tar.gz"
        path.unlink()
        with self.assertRaisesRegex(ValueError, "Missing or unsafe"):
            self.verify()
        path.symlink_to(self.directory / "jcode-linux-aarch64.tar.gz")
        with self.assertRaisesRegex(ValueError, "Missing or unsafe"):
            self.verify()

    def test_wrong_commit_or_repaired_provenance_rejected(self):
        path = self.directory / "release-provenance.json"
        original = json.loads(path.read_text())
        for field, value in (("tag", "v0.98.0"), ("tag_commit", "b" * 40),
                             ("repair", "windows-listener"), ("eligibility_policy", "bypassed")):
            with self.subTest(field=field):
                data = dict(original, **{field: value})
                path.write_text(json.dumps(data))
                self.write_checksums()
                with self.assertRaisesRegex(ValueError, "provenance"):
                    self.verify()

    def test_draft_lookup_lists_releases_instead_of_tag_endpoint(self):
        draft = dict(metadata(), draft=True)
        calls = []

        def fake_check_output(args):
            calls.append(args)
            if "releases/tags/" in args[-1]:
                raise AssertionError("tag endpoint 404s for drafts")
            page = int(args[-1].rsplit("page=", 1)[1])
            if page == 1:
                return json.dumps([{"tag_name": f"v0.0.{i}"} for i in range(100)]).encode()
            return json.dumps([draft]).encode()

        original = verifier.subprocess.check_output
        verifier.subprocess.check_output = fake_check_output
        self.addCleanup(setattr, verifier.subprocess, "check_output", original)
        found = verifier.fetch_release_metadata("o/r", TAG, allow_draft=True)
        self.assertEqual(found, draft)
        self.assertEqual(len(calls), 2)

    def test_draft_lookup_rejects_missing_or_duplicate_tag(self):
        original = verifier.subprocess.check_output
        self.addCleanup(setattr, verifier.subprocess, "check_output", original)
        for releases, message in (([], "No release"),
                                  ([{"tag_name": TAG}, {"tag_name": TAG}], "Multiple")):
            with self.subTest(message=message):
                verifier.subprocess.check_output = lambda args, r=releases: json.dumps(r).encode()
                with self.assertRaisesRegex(ValueError, message):
                    verifier.fetch_release_metadata("o/r", TAG, allow_draft=True)


if __name__ == "__main__":
    unittest.main()
