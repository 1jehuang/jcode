#!/usr/bin/env python3
"""Runtime directory resolution shared by the swarm and browser handoff scripts."""
import os
from pathlib import Path
import sys
import unittest

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

import benchmark_browser_handoff
import benchmark_swarm
import test_browser_handoff_live
import test_swarm

MODULES = (
    benchmark_swarm,
    test_swarm,
    benchmark_browser_handoff,
    test_browser_handoff_live,
)
VARIABLES = ("JCODE_RUNTIME_DIR", "XDG_RUNTIME_DIR", "TMPDIR")


class RuntimeDirTests(unittest.TestCase):
    def setUp(self):
        self.saved = {name: os.environ.get(name) for name in VARIABLES}
        self.platform = sys.platform
        for name in VARIABLES:
            os.environ.pop(name, None)

    def tearDown(self):
        sys.platform = self.platform
        for name, value in self.saved.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value

    def test_resolution_order_matches_the_server(self):
        for module in MODULES:
            with self.subTest(module=module.__name__):
                for name in VARIABLES:
                    os.environ.pop(name, None)

                # macOS: TMPDIR is the server runtime directory.
                sys.platform = "darwin"
                os.environ["TMPDIR"] = "/var/folders/T"
                self.assertEqual(module.runtime_dir(), Path("/var/folders/T"))

                # XDG_RUNTIME_DIR wins over TMPDIR on every platform.
                os.environ["XDG_RUNTIME_DIR"] = "/xdg/runtime"
                self.assertEqual(module.runtime_dir(), Path("/xdg/runtime"))

                # The explicit server override wins over both.
                os.environ["JCODE_RUNTIME_DIR"] = "/jcode/runtime"
                self.assertEqual(module.runtime_dir(), Path("/jcode/runtime"))

                # Non-macOS without overrides keeps the Linux default.
                os.environ.pop("JCODE_RUNTIME_DIR", None)
                os.environ.pop("XDG_RUNTIME_DIR", None)
                sys.platform = "linux"
                self.assertEqual(
                    module.runtime_dir(), Path(f"/run/user/{os.getuid()}")
                )

    def test_debug_socket_uses_the_runtime_directory(self):
        for module in (benchmark_swarm, test_swarm):
            with self.subTest(module=module.__name__):
                self.assertTrue(
                    module.DEBUG_SOCKET.endswith("/jcode-debug.sock"),
                    module.DEBUG_SOCKET,
                )


if __name__ == "__main__":
    unittest.main()
