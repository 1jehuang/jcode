"""Exercise the production log job against a private directory, never live logs."""
from datetime import date, datetime, timedelta, timezone
import gzip
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
import unittest


JOB = Path(__file__).resolve().with_name('jcode-serverless-compact-logs')
QUIET = 'some avg10=0.00 avg60=0.49 avg300=0.62 total=13000\n'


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

    def compact_on_host(self, kib, pressure, *args, free_bytes=None, script=None):
        # Redirect procfs only in the test copy. The installed job must not
        # trust budget overrides from its environment or the log directory.
        with TemporaryDirectory(dir=self.root) as tmp:
            proc = Path(tmp)
            (proc / 'meminfo').write_text(f'MemAvailable: {kib} kB\n')
            (proc / 'pressure').mkdir()
            if pressure is not None:
                (proc / 'pressure/memory').write_text(pressure)
            script = (script or JOB.read_text()).replace('/proc/', f'{shlex.quote(tmp)}/')
            if free_bytes is not None:
                script = f'df() {{ echo {free_bytes}; }}\n' + script
            subprocess.run(['bash', '-c', script, JOB.name, *(args or [self.root])],
                           check=True, timeout=30)

    def test_quiet_small_host_can_compact_both_formats_but_not_open_logs(self):
        log = self.log(2)
        memory = self.root / 'memory'
        memory.mkdir()
        sample = memory / 'server-runtime-memory-2000-01-01.jsonl'
        sample.write_bytes(self.data)
        os.utime(sample, ns=(self.old, self.old))
        with log.open('ab'):
            self.compact_on_host(352 * 1024, QUIET)
            self.assertEqual(log.read_bytes(), self.data)
        self.compact_on_host(352 * 1024, QUIET)
        self.compact_on_host(352 * 1024, QUIET, memory, '--memory')
        self.assertFalse(log.exists())
        self.assertFalse(sample.exists())
        self.assertEqual(subprocess.check_output(['zstd', '-qdc', log.with_suffix('.zst.log')]),
                         self.data)
        self.assertEqual(gzip.decompress(sample.with_suffix('.gz.jsonl').read_bytes()), self.data)

    def test_small_host_defers_on_stalls_missing_pressure_or_insufficient_space(self):
        log = self.log(1)
        for mib, psi, disk in [
            (320, QUIET, None),
            (352, None, None),
            (352, 'some avg10=0.00 avg60=?\n', None),
            (352, QUIET.replace('avg10=0.00', 'avg10=0.01'), None),
            (512, QUIET.replace('avg60=0.49', 'avg60=0.50'), None),
            (352, QUIET, 128 * 1024**2 + 2 * len(self.data)),
        ]:
            with self.subTest(mib=mib, psi=psi, disk=disk):
                self.compact_on_host(mib * 1024, psi, free_bytes=disk)
                self.assertEqual(list(self.root.iterdir()), [log])
                self.assertEqual(log.read_bytes(), self.data)
        # Preserve the existing high-memory path on kernels without PSI.
        self.compact_on_host(513 * 1024, None)
        self.assertTrue(log.with_suffix('.zst.log').exists())

    def test_stream_limits_and_failed_comparison_leave_original_intact(self):
        log = self.log(1)
        with TemporaryDirectory() as tmp:
            limits = Path(tmp) / 'limits'
            # Observe the real child limits, then deliberately fail comparison.
            for name, action in [('zstd', 'exec /usr/bin/zstd "$@"'),
                                 ('cmp', 'cat >/dev/null\nexit 1')]:
                shim = Path(tmp) / name
                shim.write_text(f'#!/bin/bash\nulimit -Sv >>{shlex.quote(str(limits))}\n{action}\n')
                shim.chmod(0o700)
            script = JOB.read_text().replace('PATH=/usr/bin:', f'PATH={shlex.quote(tmp)}:/usr/bin:')
            for inherited, expected in [('', '32768'), ('ulimit -Sv 28672\n', '28672')]:
                limits.write_text('')
                self.compact_on_host(352 * 1024, QUIET, script=inherited + script)
                self.assertEqual(limits.read_text().splitlines(), [expected] * 3)
                self.assertEqual(list(self.root.iterdir()), [log])
                self.assertEqual(log.read_bytes(), self.data)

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
