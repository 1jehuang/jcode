import os
import pathlib
import re
import struct
import subprocess
import sys
import tempfile
import unittest
import uuid
import zlib


ROOT = pathlib.Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/jcode-tui/src/tui/app/helpers_environment.rs"
def png_chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


PNG = (
    b"\x89PNG\r\n\x1a\n"
    + png_chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
    + png_chunk(b"IDAT", zlib.compress(b"\x00\xff\x00\x00"))
    + png_chunk(b"IEND", b"")
)


@unittest.skipUnless(sys.platform == "darwin", "requires macOS AppKit")
class ClipboardAppleScriptTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.board = "jcode-test-" + uuid.uuid4().hex
        self.output = pathlib.Path(self.temp.name) / 'out "quoted".png'
        self.addCleanup(self.clear_board)

    def run_script(self, script):
        return subprocess.run(
            ["osascript", "-l", "AppleScript", "-e", script],
            capture_output=True, text=True, check=True,
            env={**os.environ, "JCODE_CLIPBOARD_OUTPUT": str(self.output)},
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
