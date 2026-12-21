"""Exercise the production log job against a private directory, never live logs."""
from datetime import date, datetime, timedelta, timezone
import gzip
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
@unittest.skipUnless(all(shutil.which(cmd) for cmd in ('fuser', 'zstd', 'gzip', 'flock')), 'needs host tools')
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

    def test_memory_requires_opt_in_and_keeps_utc_day_and_open_logs_plain(self):
        memory = self.root / 'memory'
        memory.mkdir()
        today = datetime.now(timezone.utc).date()
        past = today - timedelta(days=1)
        closed = memory / f'server-runtime-memory-{past}.jsonl'
        active = memory / f'client-runtime-memory-{past}.jsonl'
        protected = [memory / f'server-runtime-memory-{today}.jsonl',
                     memory / f'other-runtime-memory-{past}.jsonl',
                     memory / 'server-runtime-memory-2001-02-29.jsonl',
                     memory / 'session.jsonl']
        for path in [closed, active, *protected]:
            path.write_bytes(self.data)
            os.utime(path, ns=(self.old, self.old))
        subprocess.run([JOB, memory], check=True, timeout=30)
        self.assertTrue(closed.exists())
        protected.append(memory / 'jcode-2000-01-01.log')
        protected[-1].write_bytes(self.data)
        os.utime(protected[-1], ns=(self.old, self.old))
        # Exercise a host one day ahead or behind UTC, regardless of test time.
        tz = 'UTC-14' if datetime.now(timezone.utc).hour >= 10 else 'UTC+12'

        def compact():
            subprocess.run([JOB, memory, '--memory'], env={**os.environ, 'TZ': tz},
                           check=True, timeout=30)

        with active.open('ab'):
            compact()
            self.assertTrue(active.exists())
            self.assertFalse(closed.exists())
        compact()
        compact()
        for path in (closed, active):
            archive = path.with_suffix('.gz.jsonl')
            self.assertFalse(path.exists())
            self.assertEqual(gzip.decompress(archive.read_bytes()), self.data)
            self.assertEqual(archive.stat().st_mtime_ns, self.old)
            self.assertEqual(archive.stat().st_mode & 0o777, 0o600)
        self.assertTrue(all(path.read_bytes() == self.data for path in protected))

    def test_memory_skips_symlinks_existing_destinations_and_other_directories(self):
        memory = self.root / 'memory'
        memory.mkdir()
        unrelated = self.root / 'server-runtime-memory-2000-01-01.jsonl'
        unrelated.write_bytes(self.data)
        os.utime(unrelated, ns=(self.old, self.old))
        bad = subprocess.run([JOB, self.root, '--memory'], capture_output=True, timeout=30)
        self.assertNotEqual(bad.returncode, 0)
        self.assertEqual(unrelated.read_bytes(), self.data)
        (memory / unrelated.name).symlink_to(unrelated)
        original = memory / 'client-runtime-memory-2000-01-02.jsonl'
        original.write_bytes(self.data)
        os.utime(original, ns=(self.old, self.old))
        original.with_suffix('.gz.jsonl').write_bytes(b'keep')
        before = {p: p.read_bytes() for p in memory.iterdir()}
        subprocess.run([JOB, memory, '--memory'], check=True, timeout=30)
        self.assertEqual(before, {p: p.read_bytes() for p in memory.iterdir()})


if __name__ == '__main__':
    unittest.main()
