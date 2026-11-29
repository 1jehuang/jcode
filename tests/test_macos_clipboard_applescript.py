import base64
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest
import uuid


ROOT = pathlib.Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/jcode-tui/src/tui/app/helpers_environment.rs"
PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+nmZ0AAAAASUVORK5CYII="
)


@unittest.skipUnless(sys.platform == "darwin", "requires macOS AppKit")
class ClipboardAppleScriptTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.board = "jcode-test-" + uuid.uuid4().hex
        self.output = pathlib.Path(self.temp.name) / "out.png"
        self.addCleanup(self.clear_board)

    def run_script(self, script):
        return subprocess.run(
            ["osascript", "-l", "AppleScript", "-e", script],
            capture_output=True, text=True, check=True,
        ).stdout.strip()

    def clear_board(self):
        self.run_script(
            'use framework "AppKit"\n'
            f'set pb to current application\'s NSPasteboard\'s pasteboardWithName:"{self.board}"\n'
            "pb's releaseGlobally()"
        )

    def probe(self):
        source = SOURCE.read_text()
        section = source.split('// macOS: use osascript', 1)[1]
        script = re.search(r'r#"(.*?)"#', section, re.S).group(1)
        script = script.replace('{}', str(self.output))
        script = script.replace(
            "NSPasteboard's generalPasteboard()",
            f'NSPasteboard\'s pasteboardWithName:"{self.board}"',
        )
        return self.run_script(script)

    def test_non_image_pasteboard_returns_none(self):
        self.run_script(
            'use framework "AppKit"\n'
            f'set pb to current application\'s NSPasteboard\'s pasteboardWithName:"{self.board}"\n'
            "pb's clearContents()\n"
            "pb's setString:\"text only\" forType:(current application's NSPasteboardTypeString)"
        )
        self.assertEqual(self.probe(), "none")
        self.assertFalse(self.output.exists())

    def test_image_pasteboard_writes_png(self):
        image = pathlib.Path(self.temp.name) / "input.png"
        image.write_bytes(PNG)
        self.run_script(
            'use framework "AppKit"\n'
            f'set pb to current application\'s NSPasteboard\'s pasteboardWithName:"{self.board}"\n'
            "pb's clearContents()\n"
            f'set d to current application\'s NSData\'s dataWithContentsOfFile:"{image}"\n'
            "pb's setData:d forType:(current application's NSPasteboardTypePNG)"
        )
        self.assertEqual(self.probe(), "ok")
        self.assertTrue(self.output.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"))


if __name__ == "__main__":
    unittest.main()
