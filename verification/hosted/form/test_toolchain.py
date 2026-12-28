"""Network-free tests for Form tooling. No compiler checkout is required."""

from hashlib import sha256
from io import BytesIO
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import toolchain


# Exercise the real paths with small, distinct stand-ins for the pinned bytes.
BASE = f"https://raw.githubusercontent.com/1jehuang/form-lang/{toolchain.REVISION}"
INPUTS = {name: name.encode() for name in toolchain._FILES}
PINS = {name: (len(data), sha256(data).hexdigest()) for name, data in INPUTS.items()}


@patch.dict(os.environ)
@patch.object(toolchain.platform, "system", lambda: "Linux")
@patch.object(toolchain.platform, "machine", lambda: "x86_64")
@patch.object(toolchain, "_FILES", PINS)
@patch.object(toolchain, "urlopen")
class ToolchainTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.dest = self.root / "dest"
        self.dest.mkdir()
        (self.root / "FormLang").mkdir()
        for name, data in INPUTS.items():
            (self.root / name).write_bytes(data)

    def check_stage(self):
        binary = toolchain.stage(self.dest)
        self.assertEqual(binary, self.dest / "form")
        self.assertEqual({p.name: p.read_bytes() for p in self.dest.iterdir()},
                         {Path(name).name: data for name, data in INPUTS.items()})
        for path in self.dest.iterdir():
            self.assertFalse(path.is_symlink())
            self.assertEqual(bool(path.stat().st_mode & 0o111), path == binary)

    def test_offline_stages_only_pinned_files(self, download):
        os.environ["FORM_LANG_DIR"] = str(self.root)
        (self.root / "FormLang/Extra.form").touch()
        self.check_stage()
        download.assert_not_called()

    def test_offline_rejects_tampering_without_fallback_or_partial_writes(self, download):
        os.environ["FORM_LANG_DIR"] = str(self.root)
        for name, data in INPUTS.items():
            with self.subTest(name=name):
                path = self.root / name
                path.write_bytes(b"!" + data[1:])
                with self.assertRaisesRegex(RuntimeError, name):
                    toolchain.stage(self.dest)
                self.assertFalse(any(self.dest.iterdir()))
                path.write_bytes(data)
        download.assert_not_called()

    def test_online_fetches_only_pinned_revision(self, download):
        os.environ.pop("FORM_LANG_DIR", None)
        responses = {f"{BASE}/{name}": data for name, data in INPUTS.items()}
        download.side_effect = lambda url, timeout: BytesIO(responses.pop(url))
        self.check_stage()
        self.assertFalse(responses)

    def test_online_rejects_tampering_before_staging_verifier(self, download):
        os.environ.pop("FORM_LANG_DIR", None)
        for name in ("form", "FormLang/TsoLogic.form"):
            with self.subTest(name=name):
                responses = {f"{BASE}/{key}": data for key, data in INPUTS.items()}
                responses[f"{BASE}/{name}"] = b"!" * len(INPUTS[name])
                download.side_effect = lambda url, timeout: BytesIO(responses[url])
                with self.assertRaisesRegex(RuntimeError, name):
                    toolchain.stage(self.dest)
                self.assertFalse(any(self.dest.iterdir()))

    def test_existing_import_is_not_overwritten(self, download):
        existing = self.dest / "Lease.form"
        existing.write_bytes(b"existing")
        with self.assertRaisesRegex(RuntimeError, "empty"):
            toolchain.stage(self.dest)
        self.assertEqual(existing.read_bytes(), b"existing")
        download.assert_not_called()
