"""Exercise the production log job against a private directory, never live logs."""
from datetime import date, timedelta
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import unittest


JOB = Path(__file__).resolve().with_name('jcode-serverless-compact-logs')


@unittest.skipUnless(sys.platform == 'linux' and os.geteuid() != 0, 'requires unprivileged Linux')
@unittest.skipUnless(all(shutil.which(cmd) for cmd in ('fuser', 'zstd', 'flock')), 'needs host tools')
class LogCompaction(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.old = time.time_ns() - 86400 * 10**9
        self.data = b'log line\n' * 140000

    def log(self, days):
        path = self.root / f'jcode-{date.today() - timedelta(days=days)}.log'
        path.write_bytes(self.data)
        os.utime(path, ns=(self.old, self.old))
        return path

    def compact(self):
        subprocess.run([JOB, self.root], check=True, timeout=30)

    def test_only_compact_after_writer_closes_and_preserve_expiry(self):
        path = self.log(2)
        archived = path.with_suffix('.zst.log')
        with path.open('ab'):
            self.compact()
            self.assertEqual(path.read_bytes(), self.data)
            self.assertFalse(archived.exists())
        self.compact()
        self.compact()
        self.assertEqual(list(self.root.iterdir()), [archived])
        self.assertEqual(archived.stat().st_mtime_ns, self.old)
        self.assertEqual(archived.stat().st_mode & 0o777, 0o600)
        self.assertEqual(subprocess.check_output(['zstd', '-qdc', archived]), self.data)

    def test_do_not_touch_ineligible_files_or_replace_an_archive(self):
        today = self.log(0)
        self.log(1).touch()
        self.log(2).with_suffix('.zst.log').write_bytes(b'keep')
        os.link(self.log(3), self.root / 'other-link')
        (self.root / 'jcode-2000-02-01.log').symlink_to(today)
        (self.root / 'memory.jsonl').write_bytes(self.data)
        self.log(4).write_bytes(b'small')
        before = {p: p.read_bytes() for p in self.root.iterdir()}
        self.compact()
        self.assertEqual(before, {p: p.read_bytes() for p in self.root.iterdir()})


if __name__ == '__main__':
    unittest.main()
