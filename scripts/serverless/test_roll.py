"""Offline integration tests. No real service, network, process or firewall access."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
from pathlib import Path
import shlex
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch


SWITCH = '''#!/bin/sh
set -eu
rule() {
 /usr/sbin/iptables -w 10 -t nat "$1" OUTPUT -p tcp --dport 8788 -m comment --comment jcode-gen-GEN -j REDIRECT --to-ports PORT
}
case "${1:-}" in
 start)
  test ! -f unready
  if ! rule -C 2>/dev/null; then
   /usr/sbin/iptables -w 10 -t nat -I OUTPUT 1 -p tcp --dport 8788 -m comment --comment jcode-gen-GEN -j REDIRECT --to-ports PORT
  fi
  ;;
 stop) if rule -C 2>/dev/null; then rule -D; fi ;;
 *) exit 2 ;;
esac
'''


class RollTest(unittest.TestCase):
    def setUp(self):
        loader = SourceFileLoader('roll', str(Path(__file__).with_name('jcode-serverless-roll')))
        r = self.r = module_from_spec(spec_from_loader('roll', loader))
        loader.exec_module(r)
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        r.SYSTEMD = r.LIBEXEC = root
        r.PROC, r.RELEASES = root / 'proc', root / 'releases'
        self.previous = 'abcdef123'
        self.old = 'jcode-serverless-gen20261212clock'
        self.new = 'jcode-serverless-genroll123456789'
        self.guard = root / f'{self.new}.service.d/roll-private.conf'
        self.guarded = False
        (root / f'{self.old}.service').write_text(
            f'[Service]\nRestart=always\nRestartForceExitStatus=1\nExecStart={r.RELEASES}/gen-abcdef123/jcode '
            'gateway --bind 127.0.0.1:8803\n')
        (root / f'{self.old}-switch.service').write_text(
            f'[Unit]\nRequires={self.old}.service\nAfter={self.old}.service\n'
            f'[Service]\nExecStart={root}/{self.old}-switch\n')
        (root / f'{self.old}-switch').write_text(
            SWITCH.replace('GEN', '20261212clock').replace('PORT', '8803'))
        self.events = []
        self.active = 8803
        self.draining = self.candidate_draining = self.allow_anon = False
        self.recovery = b'off'
        self.peers = b''
        self.pids = {self.old: '31'}
        self.listeners = {}
        self.on_enable = None
        self.caps = ['exact_route.v1', 'handoff.v1', 'handoff.guarded.v1', 'handoff.delivery.v1']
        self.old_caps = self.caps.copy()
        self.runtimes, self.semvers, self.posts = {}, {}, []
        self.broken = 0
        self.unready = self.partial = False
        self.resumed = 0
        self.activity = dict(active_turns=0, active_workers=[])
        r.run = self.command
        r.verify_release = Mock()
        r.environ = lambda pid: ({b'JCODE_ADMIN_TOKEN': b'private',
                                   b'JCODE_SERVERLESS_PHONE_PEERS': b'99:77:8803:8:7'} if pid == '31' else
                                  {b'JCODE_SERVERLESS_RECOVER_INFLIGHT': self.recovery,
                                   b'JCODE_SERVERLESS_PHONE_PEERS': self.peers})
        r.request = self.request
        (r.PROC / 'pressure').mkdir(parents=True)
        (r.PROC / 'meminfo').write_text('MemAvailable: 1100000 kB\nSwapFree: 1500000 kB\n')
        (r.PROC / 'pressure/memory').write_text('full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n')

    def peer(self, revision, process, port):
        r = self.r
        r.trusted = Mock(return_value=True)  # Simulate root ownership of fixture files.
        unit = r.SYSTEMD / f'jcode-serverless-genroll{revision}.service'
        binary = r.RELEASES / f'gen-{revision}' / 'jcode'
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.touch()
        if not unit.exists():
            unit.write_text(f'[Service]\nExecStart={binary} server serverless-gateway '
                            f'--bind 127.0.0.1:{port}\n')
        self.pids[unit.stem] = str(process)
        proc = r.PROC / str(process)
        (proc / 'fd').mkdir(parents=True)
        (proc / 'exe').symlink_to(binary)
        (proc / 'stat').write_text(f'{process} (some ) name) S ' + '0 ' * 18 + f'{10000+process} 0')
        (proc / 'fd/12').symlink_to(f'socket:[{9000+process}]')
        self.listeners[port] = (f'LISTEN 0 128 127.0.0.1:{port} 0.0.0.0:* '
                                f'users:(("jcode",pid={process},fd=12)) uid:1001 ino:{9000+process} sk:3')
        return unit

    def mobile(self):
        # Model the first upgrade from a wrapped, cloud-capable pre-owner generation.
        previous = 'b626a189a'
        old = f'jcode-serverless-genroll{previous}'
        for path, body, _ in self.r.templates(self.old, old, 8803, 8803, previous, self.previous,
                                              '99:77:8801:8:7'):
            path.write_text(body)
        (self.r.SYSTEMD / f'{self.old}.service').unlink()
        del self.pids[self.old]
        self.old, self.previous = old, previous
        self.peer(previous, 31, 8803)
        self.peers = b'31:10031:8803:12:9031'
        self.old_caps.append('mobile.cloud.v1')
        self.caps.extend(['mobile.cloud.v1', 'mobile.owner.v1'])

    def command(self, exe, *args):
        if exe == 'ss':
            port = int(args[-1].split(':')[-1])
            if args[0] == '-Hlnt':
                return ''
            if args[0] == '-Hlnpte':
                return self.listeners.get(port, '')
            return self.listeners.get(port,
                f'LISTEN 0 128 127.0.0.1:{port} 0.0.0.0:* pid={31 if port == 8803 else 32},')
        if exe == 'iptables':
            if '-D' in args:
                self.assertIn(self.new, args)
                self.assertEqual(args[-1], '8804')
                self.active = 8803
                return ''
            tag = self.old if self.active == 8803 else self.new
            return f'-A OUTPUT -p tcp --dport 8788 --comment {tag} -j REDIRECT --to-ports {self.active}'
        self.assertEqual(exe, 'systemctl')
        self.events.append(args)
        if args[0] == 'list-units':
            self.assertEqual(args[-1], 'jcode-serverless-genroll*.service')
            return '\n'.join(f'{unit}.service loaded active running' for unit, pid in self.pids.items()
                             if unit.startswith('jcode-serverless-genroll') and pid != '0')
        if args[0] == 'show' and args[2] == 'MainPID':
            return self.pids.get(args[-1], '0')
        if args == ('daemon-reload',):
            self.guarded = self.guard.exists()
        if args[0] == 'show' and args[-1] == self.new:
            if args[2] == 'Restart':
                return 'no' if self.guarded else 'always'
            if args[2] == 'RestartForceExitStatus':
                return '' if self.guarded else '1'
            if args[2] == 'DropInPaths' and self.guarded:
                return str(self.guard)
        if args == ('start', self.new):
            self.assertTrue(self.guarded)
            self.assertEqual(self.guard.read_text(), '[Service]\nRestart=no\nRestartForceExitStatus=\n')
            self.pids[self.new] = '32'
        if args == ('stop', self.new):
            self.pids.pop(self.new, None)
        if args == ('enable', self.new) and self.on_enable:
            self.on_enable()
        if args == ('enable', '--now', self.new + '-switch'):
            self.assertFalse(self.guarded)
            if self.unready:
                raise self.r.Refused('switch readiness timed out')
            self.active = 8804
            if self.partial:
                raise self.r.Refused('switch partially failed')
        if args == ('disable', '--now', self.new + '-switch'):
            self.assertFalse(self.draining)
            if not self.partial:
                self.active = 8803
        return ''

    def upgrade(self, *, legacy=False):
        for port, caps, revision, semver in [(8803, self.old_caps, self.previous, '1.2.3'),
                                             (8804, self.caps, '123456789', '9.0.0')]:
            if port == 8803 and legacy:
                continue
            caps.append('runtime.upgrade.v1')
            self.semvers[port] = semver
            self.runtimes[port] = dict(revision=revision, semver=semver, protocol=2,
                                       min_protocol=1, checkpoint=1)

    def request(self, port, path, token=None, method='GET', body=None):
        front = port == 8788
        if front:
            port = self.active
            if path == '/health' and port == 8804:
                self.broken -= 1
                if self.broken == 0:
                    return 503, b'{}'
        if path == '/health':
            caps = self.caps if port == 8804 else self.old_caps
            health = dict(ok=True, capabilities=caps)
            if port in self.runtimes:
                health['runtime'] = self.runtimes[port]
            return 200, json.dumps(health)
        if token is None:
            return (200 if port == 8804 and self.allow_anon else 401), b''
        self.assertEqual(token, b'private')
        if path == '/v1/admin/status':
            if front:
                self.events.append('restored status' if port == 8803 else 'candidate status')
            return 200, json.dumps(dict(ok=True, version=self.previous if port == 8803 else '123456789',
                                        runtime_semver=self.semvers.get(port),
                                        resumed_on_boot=self.resumed, **self.activity,
                                        draining=self.draining if port == 8803 else self.candidate_draining))
        reply = {}
        if body is not None:
            reply['target'] = json.loads(body)
            self.assertIsInstance(reply['target'], dict)
        self.posts.append((port, path, reply.get('target')))
        if port == 8804:
            self.events.append(('candidate', path))
            self.assertEqual((method, path), ('POST', '/v1/admin/drain'))
            self.assertEqual(self.active, 8803)
            self.assertFalse(self.draining)
            self.candidate_draining = True
            return 200, json.dumps(dict(draining=True, **reply))
        self.assertEqual((port, method), (8803, 'POST'))
        self.assertIn(path, ('/v1/admin/drain', '/v1/admin/undrain'))
        self.events.append(path)
        if 'handoff.v1' not in self.old_caps:
            return 404, b''
        self.draining = path.endswith('/drain')
        return 200, json.dumps(dict(draining=self.draining, **reply))

    def roll(self):
        self.r.roll(self.previous, '123456789')

    def assert_private_retained(self):
        self.assertEqual(self.active, 8803)
        self.assertFalse(self.draining or self.candidate_draining)
        self.assertNotIn(('enable', '--now', self.new + '-switch'), self.events)
        self.assertNotIn(('stop', self.old), self.events)
        self.assertNotIn(('stop', self.new), self.events)
        self.assertNotIn(('disable', '--now', self.new), self.events)
        self.assertIn(('disable', self.new), self.events)
        self.assertTrue(self.guarded)
        self.assertTrue((self.r.SYSTEMD / f'{self.new}.service').exists())
        self.assertFalse((self.r.SYSTEMD / f'{self.new}-switch.service').exists())
        self.assertFalse((self.r.LIBEXEC / f'{self.new}-switch').exists())

    def reset_retained_fixture(self):
        # Each subtest represents a separate roll on a clean host.
        self.pids.pop(self.new)
        self.guard.unlink()
        self.guard.parent.rmdir()
        (self.r.SYSTEMD / f'{self.new}.service').unlink()
        self.guarded = False
        self.events.clear()

    def refused_before_switch(self, reason, *, retained=False):
        with self.assertRaisesRegex(self.r.Refused, reason):
            self.roll()
        if retained:
            self.assert_private_retained()
            return
        self.assertEqual(self.active, 8803)
        self.assertFalse(self.draining)
        self.assertNotIn(('enable', '--now', self.new + '-switch'), self.events)
        self.assertNotIn(('stop', self.old), self.events)
        self.assertFalse((self.r.SYSTEMD / f'{self.new}.service').exists())
        self.assertFalse(self.guard.parent.exists())

    def test_low_memory_blocks_overlap_without_disturbing_current(self):
        for counters in ['MemAvailable: 210000 kB\nSwapFree: 212 kB\n',
                         'MemAvailable: 380000 kB\nSwapFree: 2180000 kB\n',
                         'MemAvailable: 900000 kB\nSwapFree: 40000 kB\n',
                         'MemAvailable: 900000 kB\n', 'MemAvailable: 6 GB\n']:
            with self.subTest(counters=counters):
                (self.r.PROC / 'meminfo').write_text(counters)
                with self.assertRaises(self.r.Refused):
                    self.roll()
                self.assertNotIn(('start', self.new), self.events)
                self.assertEqual(self.active, 8803)
                self.assertFalse(self.draining)

    def test_ineffective_restart_guard_cleans_files_before_start(self):
        def ignored_guard(exe, *args):
            if args == ('show', '-p', 'Restart', '--value', self.new):
                return 'always'
            return self.command(exe, *args)

        self.r.run = ignored_guard
        self.refused_before_switch('cannot suppress')
        self.assertNotIn(('start', self.new), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_ambiguous_start_retains_private_unit_and_blocks_automatic_retry(self):
        def lost_ack(exe, *args):
            result = self.command(exe, *args)
            if args == ('start', self.new):
                raise TimeoutError
            return result

        self.r.run = lost_ack
        with self.assertRaises(TimeoutError):
            self.roll()
        self.assert_private_retained()
        self.assertEqual(self.pids[self.new], '32')
        with self.assertRaisesRegex(self.r.Refused, 'stale overrides'):
            self.roll()
        self.assertEqual(self.events.count(('start', self.new)), 1)
        self.assert_private_retained()

    def pressure_during_probe(self):
        def probe(*args, **kwargs):
            if args[0] == 8804:
                (self.r.PROC / 'pressure/memory').write_text('full avg10=1.00 avg60=0.00\n')
            return self.request(*args, **kwargs)
        self.r.request = probe

    def test_pressure_unstages_proven_idle_private_candidate(self):
        self.pressure_during_probe()
        self.refused_before_switch('stalls')
        self.assertIn(('stop', self.new), self.events)

    def test_pressure_retains_inbox_candidate_even_with_zero_activity(self):
        self.caps.append('native.inbox.v1')  # First upgrade, not on the old front.
        self.pressure_during_probe()
        self.refused_before_switch('stalls', retained=True)

    def test_pressure_retains_busy_or_unverified_candidate(self):
        for activity in ({}, dict(active_turns=False, active_workers=[]), dict(active_turns=1, active_workers=[]),
                         dict(active_turns=0, active_workers=[{}])):
            with self.subTest(activity=activity):
                self.activity = activity
                self.pressure_during_probe()
                self.refused_before_switch('stalls', retained=True)
                self.reset_retained_fixture()
                (self.r.PROC / 'pressure/memory').write_text('full avg10=0.00 avg60=0.00\n')

    def test_guard_clear_failure_after_enable_reprotects_private_inbox(self):
        self.caps.append('native.inbox.v1')

        def stale_guard(exe, *args):
            if args == ('show', '-p', 'DropInPaths', '--value', self.new):
                return str(self.guard)
            return self.command(exe, *args)

        self.r.run = stale_guard
        self.refused_before_switch('guard not cleared', retained=True)
        self.assertIn(('enable', self.new), self.events)

    def test_switch_and_next_template(self):
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertTrue(self.draining)
        self.assertNotIn(('stop', self.old), self.events)
        service = (self.r.SYSTEMD / f'{self.new}.service').read_text()
        self.assertIn('Restart=always\nRestartForceExitStatus=1\n', service)
        self.assertFalse(self.guard.parent.exists())
        self.assertIn('JCODE_SERVERLESS_RECOVER_INFLIGHT=off', service)
        self.assertIn(self.r.HOOK, service)
        files = self.r.templates(self.new, 'jcode-serverless-genroll999999999', 8804, 8805,
                                 '999999999', '123456789')
        self.assertEqual(files[0][1].count('JCODE_RUNTIME_VERSION='), 1)
        self.assertIn('gen-999999999/jcode', files[0][1])
        self.assertIn(f'After={self.new}-switch.service', files[2][1])

    def test_switch_readiness_inherited_once_before_existing_checks(self):
        root = self.r.SYSTEMD
        path = root / f'{self.old}-switch.service'
        path.write_text(path.read_text().replace('[Service]', '[Service]\nExecStartPre=/usr/bin/true'))
        self.roll()
        first = (root / f'{self.new}-switch.service').read_text()
        next_unit = 'jcode-serverless-genroll999999999'
        files = self.r.templates(self.new, next_unit, 8804, 8810, '999999999', '123456789')
        for unit, port, switch in [(self.new, 8804, first), (next_unit, 8810, files[2][1])]:
            with self.subTest(unit=unit):
                self.assertIn(f'Requires={unit}.service\nAfter={unit}.service', switch)
                lines = switch.splitlines()
                checks = [line for line in lines if line.startswith('ExecStartPre=')]
                self.assertEqual(len(checks), 2)
                self.assertEqual(shlex.split(checks[0].removeprefix('ExecStartPre=')), [
                    '/usr/bin/curl', '--disable', '--noproxy', '*', '--fail', '--silent', '--show-error',
                    '--retry-connrefused', '--retry', '15', '--retry-delay', '1', '--retry-max-time', '30',
                    '--max-time', '3', '--output', '/dev/null', f'http://127.0.0.1:{port}/health'])
                self.assertEqual(checks[1], 'ExecStartPre=/usr/bin/true')
                self.assertLess(lines.index(checks[1]), lines.index(f'ExecStart={root}/{unit}-switch'))

    def test_restarted_switch_only_rejoins_its_fallback_slot(self):
        root = self.r.SYSTEMD
        # Exercise the actual generated shell, flock and ranking code. Never call
        # system iptables. The mock uses the real -S, -C, -D and -I conventions.
        (root / 'iptables').write_text(f'#!{sys.executable}\n' + r'''
from pathlib import Path
import sys
path = Path('rules')
rules = path.read_text().splitlines()
op, chain, *args = sys.argv[5:]
assert chain == 'OUTPUT'
if op == '-S':
    if Path('read-error').exists(): sys.exit(2)
    print('-P OUTPUT ACCEPT', *rules, sep='\n')
    sys.exit(0)
if op == '-I': index = int(args.pop(0)) - 1
rule = '-A OUTPUT ' + ' '.join(args)
if op == '-C': sys.exit(0 if rule in rules else 1)
if op == '-D': rules.remove(rule)
elif op == '-I':
    assert 0 <= index <= len(rules)
    rules.insert(index, rule)
else: sys.exit(3)
path.write_text('\n'.join(rules) + '\n')
''')
        (root / 'iptables').chmod(0o755)
        rules = root / 'rules'
        unrelated = '-A OUTPUT -p tcp --dport 80 -j ACCEPT\n'
        rules.write_text(unrelated)

        def run(port, action='start'):
            script = SWITCH.replace('GEN', f'roll{port}').replace('PORT', str(port))
            body = self.r.ordered_switch(script, port)
            self.assertEqual(body, self.r.ordered_switch(body, port))
            body = body.replace('/usr/sbin/iptables', './iptables').replace(
                '/run/jcode-serverless-switch.lock', 'switch.lock')
            return subprocess.Popen(['/bin/sh', '-c', body, 'switch', action], cwd=root)

        def ports():
            text = rules.read_text()
            self.assertEqual(text.count(unrelated), 1)
            return [int(row.split()[-1]) for row in text.splitlines() if '--dport 8788 ' in row]

        boot = [run(p) for p in (8908, 8902, 8903, 8907, 8903)]
        self.assertEqual([p.wait(timeout=15) for p in boot], [0] * len(boot))
        self.assertEqual(ports(), [8908, 8907, 8903, 8902])
        self.assertEqual(run(8903, 'stop').wait(), 0)
        rules.write_text(rules.read_text().replace(unrelated, '').replace('\n', '\n' + unrelated, 1))
        self.assertEqual(run(8903).wait(), 0)
        self.assertEqual(ports(), [8908, 8907, 8903, 8902])
        for port in (8908, 8907):
            self.assertEqual(run(port, 'stop').wait(), 0)
        self.assertEqual(ports(), [8903, 8902])
        for failure in ('unready', 'read-error'):
            (root / failure).touch()
            self.assertNotEqual(run(8909).wait(), 0)
            (root / failure).unlink()
            self.assertEqual(ports(), [8903, 8902])
        for bad in ('-A OUTPUT -p tcp --dport 8788 -j DROP\n',
                    rules.read_text().splitlines()[-1] + '\n'):
            previous = rules.read_text()
            rules.write_text(previous + bad)
            self.assertNotEqual(run(8909).wait(), 0)
            self.assertEqual(rules.read_text(), previous + bad)
            rules.write_text(previous)

    def test_switch_does_not_guess_unfamiliar_insertion_policy(self):
        with self.assertRaisesRegex(self.r.Refused, 'insertion policy'):
            self.r.ordered_switch(SWITCH.replace('OUTPUT 1 ', 'OUTPUT 2 '), 8804)

    def test_live_wrapped_service(self):
        path = self.r.SYSTEMD / f'{self.old}.service'
        path.write_text(path.read_text().replace('ExecStart=',
            'ExecStart=/usr/bin/env JCODE_SERVERLESS_RECOVER_INFLIGHT=off '
            'JCODE_SERVERLESS_PHONE_PEERS=999:111:8803:7:123 '
            'JCODE_HOME=/var/lib/jcode-serverless-parity/runtime-home TMPDIR=/var/lib/jcode-serverless-parity/tmp '))
        older = self.peer('aaaaaaa', 27, 8801)
        self.peer('bbbbbbb', 28, 8802)
        self.peers = b'27:10027:8801:12:9027,28:10028:8802:12:9028'
        self.roll()
        current = self.peer('123456789', 32, 8804)
        first = current.read_text()
        self.assertEqual(first.count('JCODE_SERVERLESS_PHONE_PEERS='), 1)
        self.assertIn(f'JCODE_SERVERLESS_PHONE_PEERS={self.peers.decode()} ', first)
        self.pids[older.stem] = '0'  # One retired, one still draining, plus the current gateway.
        peers = self.r.phone_peers(self.new, 8805)
        self.assertEqual(peers, '32:10032:8804:12:9032,28:10028:8802:12:9028')
        files = self.r.templates(self.new, 'jcode-serverless-genroll987654321', 8804, 8805,
                                 '987654321', '123456789', peers)
        self.assertEqual(files[0][1].count('JCODE_SERVERLESS_PHONE_PEERS='), 1)
        self.assertIn(f'JCODE_SERVERLESS_PHONE_PEERS={peers} ', files[0][1])
        self.assertEqual(files[0][1].count('JCODE_HOME='), 1)
        self.assertIn('JCODE_RUNTIME_VERSION=987654321', files[0][1])
        self.assertIn('TMPDIR=/var/lib/jcode-serverless-parity/tmp', files[0][1])

    def test_unsupported_listener_metadata_clears_stale_pins(self):
        self.peer('aaaaaaa', 27, 8801)
        old = self.r.SYSTEMD / f'{self.old}.service'
        old.write_text(old.read_text().replace('ExecStart=',
            'ExecStart=/usr/bin/env JCODE_SERVERLESS_PHONE_PEERS=27:10027:8803:12:9027 '))

        def unsupported(exe, *args):
            if exe == 'ss' and args[0] == '-Hlnpte':
                raise self.r.subprocess.CalledProcessError(1, 'ss')
            return self.command(exe, *args)

        self.r.run = unsupported
        self.roll()
        service = (self.r.SYSTEMD / f'{self.new}.service').read_text()
        self.assertEqual(service.count('JCODE_SERVERLESS_PHONE_PEERS='), 1)
        self.assertIn('JCODE_SERVERLESS_PHONE_PEERS= ', service)

    def test_reject_unverified_gateway_identity(self):
        r = self.r
        unit = self.peer('aaaaaaa', 27, 8801)
        self.assertEqual(r.phone_peers(self.old, 8801), '')  # Never pin the candidate itself.
        self.assertEqual(r.phone_peers(self.old, 8804), '27:10027:8801:12:9027')
        for unsafe in (unit, r.RELEASES / 'gen-aaaaaaa/jcode'):
            r.trusted.side_effect = lambda path: path != unsafe
            self.assertEqual(r.phone_peers(self.old, 8804), '')
        r.trusted.side_effect = None
        original = unit.read_text()
        unit.write_text(original.replace('ExecStart=', 'ExecStart=/usr/bin/env EXTRA=unknown '))
        self.assertEqual(r.phone_peers(self.old, 8804), '')
        for invalid in ('--bind 0.0.0.0:8801', '--bind 127.0.0.1:8801 --bind 127.0.0.1:8802',
                        '--bind 127.0.0.1:8801 --bind=127.0.0.1:8802',
                        '--bind 127.0.0.1:8788', '--bind 127.0.0.1:99999', '--bind 127.0.0.1:80'):
            unit.write_text(original.replace('--bind 127.0.0.1:8801', invalid))
            self.assertEqual(r.phone_peers(self.old, 8804), '')
        unit.write_text(original)
        with patch.object(r, 'ctl', side_effect=['27', '/etc/other.conf']):  # Unknown drop-in.
            self.assertEqual(r.phone_peers(self.old, 8804), '')
        with patch.object(r, 'pid', side_effect=['27', '28']):  # Restart during discovery.
            self.assertEqual(r.phone_peers(self.old, 8804), '')
        exe = r.PROC / '27/exe'
        alias = r.SYSTEMD / 'other-jcode'
        alias.symlink_to(exe.readlink())
        exe.unlink()
        exe.symlink_to(alias)
        self.assertEqual(r.phone_peers(self.old, 8804), '')

    def test_reject_missing_or_reused_process(self):
        r = self.r
        self.peer('aaaaaaa', 27, 8801)
        stat = r.PROC / '27/stat'
        original = stat.read_text()

        def reused(exe, *args):
            if exe == 'ss':
                stat.write_text(original.replace('10027', '10028'))
            return self.command(exe, *args)

        r.run = reused
        self.assertEqual(r.phone_peers(self.old, 8804), '')
        stat.write_text(original.replace('10027', '00123'))
        self.assertEqual(r.phone_peers(self.old, 8804), '')
        stat.unlink()
        self.assertEqual(r.phone_peers(self.old, 8804), '')

    def test_reject_ambiguous_or_stale_listener(self):
        self.peer('aaaaaaa', 27, 8801)
        (self.r.PROC / '27/fd/2').symlink_to('socket:[9027]')
        row = self.listeners[8801]
        for bad in ('', row + '\n' + row, row.replace('127.0.0.1', '0.0.0.0'),
                    row.replace(':8801', ':8802'), row.replace('pid=27', 'pid=127'),
                    row + ' users:(("other",pid=7,fd=3))',
                    row.replace('fd=12)', 'fd=12),("other",pid=7,fd=3)'),
                    row.replace('fd=12', 'fd=2'), row.replace('fd=12', 'fd=012'),
                    row.replace('ino:9027', 'ino:9028'), row + ' ino:9027'):
            with self.subTest(row=bad):
                self.listeners[8801] = bad
                self.assertEqual(self.r.phone_peers(self.old, 8804), '')

    def test_bounded_unique_peers_prefer_current(self):
        r = self.r
        for i in range(70):
            (r.SYSTEMD / f'jcode-serverless-genroll{i:07x}.service').touch()
        # Duplicate PID, port or inode, then unique pins.
        def pin(path, revision):
            i = int(revision, 16)
            return (str(100 if i == 1 else 100 + i), '12', str(9000 if i == 2 else 9000 + i),
                    '7', str(8000 if i == 3 else 8000 + i))
        r.phone_peer = pin
        old = 'jcode-serverless-genroll0000045'
        peers = r.phone_peers(old, 8804).split(',')
        self.assertEqual(len(peers), 64)
        self.assertEqual(peers[:3], ['169:12:9069:7:8069', '100:12:9000:7:8000', '104:12:9004:7:8004'])
        with self.assertRaisesRegex(r.Refused, 'conflicting'):
            r.phone_peers(old, 8804, current=('169', 9069))
        for i in range(1, 4):  # Remove duplicates, leaving 67 distinct owners.
            (r.SYSTEMD / f'jcode-serverless-genroll{i:07x}.service').unlink()
        with self.assertRaisesRegex(r.Refused, 'too many'):
            r.phone_peers(old, 8804, current=('169', 9069))
        for i in range(4, 7):
            (r.SYSTEMD / f'jcode-serverless-genroll{i:07x}.service').unlink()
        self.assertEqual(len(r.phone_peers(old, 8804, current=('169', 9069)).split(',')), 64)

    def test_mobile_first_owner_roll_includes_older_live_but_not_retired(self):
        self.mobile()
        older = self.peer('68b504192', 27, 8801)
        retired = self.peer('aaaaaaa', 28, 8802)
        self.pids[retired.stem] = '0'
        del self.listeners[8802]
        retired.write_text(retired.read_text().replace(':8802', ':8803'))  # Reused private port.
        self.peers += b',27:10027:8801:12:9027'
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertTrue(self.draining)
        self.assertNotIn(('stop', self.old), self.events)
        self.assertNotIn(('stop', older.stem), self.events)
        service = (self.r.SYSTEMD / f'{self.new}.service').read_text()
        self.assertIn(f'JCODE_SERVERLESS_PHONE_PEERS={self.peers.decode()} ', service)

    def test_mobile_candidate_requires_owner_and_all_retained_capabilities(self):
        self.mobile()
        for missing in ('mobile.owner.v1', 'mobile.cloud.v1', 'exact_route.v1'):
            with self.subTest(missing=missing):
                self.events.clear()
                self.caps.remove(missing)
                incomplete_probe = missing != 'mobile.owner.v1'
                self.refused_before_switch('mobile owner routing|capabilities', retained=incomplete_probe)
                self.assertNotIn(('enable', self.new), self.events)
                if incomplete_probe:
                    self.reset_retained_fixture()
                self.caps.append(missing)

    def test_mobile_first_enable_cannot_skip_unpinnable_legacy_front(self):
        self.caps.append('mobile.cloud.v1')
        self.refused_before_switch('mobile owner routing')
        self.caps.append('mobile.owner.v1')
        self.peer('68b504192', 27, 8801)
        self.peers = b'27:10027:8801:12:9027'  # Another valid owner is not enough.
        self.refused_before_switch('current gateway not pinned')

    def test_mobile_first_enable_from_pinnable_non_mobile_front(self):
        self.mobile()
        self.old_caps.remove('mobile.cloud.v1')
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertTrue(self.draining)

    def test_mobile_requires_exact_current_pid_and_port(self):
        self.mobile()
        for current in [('32', 8803), ('31', 8802)]:
            with self.assertRaisesRegex(self.r.Refused, 'current gateway not pinned'):
                self.r.phone_peers(self.old, 8804, current=current)

    def test_mobile_rejects_missing_candidate_pins(self):
        self.mobile()
        self.peer('68b504192', 27, 8801)
        for incomplete in (b'', self.peers, b'27:10027:8801:12:9027'):
            with self.subTest(incomplete=incomplete):
                self.peers = incomplete
                self.refused_before_switch('incorrect gateway peer settings', retained=True)
                self.reset_retained_fixture()

    def test_mobile_cannot_omit_unverified_draining_gateway(self):
        self.mobile()
        older = self.peer('68b504192', 27, 8801)
        listener = self.listeners.pop(8801)
        self.refused_before_switch('cannot verify live gateway')
        self.listeners[8801] = listener
        self.pids[older.stem] = ''  # Unknown, not confirmed inactive.
        self.refused_before_switch('cannot verify live gateway')
        self.pids[older.stem] = '27'
        older.unlink()  # Still loaded, but no longer discoverable by a filesystem glob.
        self.refused_before_switch('cannot verify live gateway')
        self.pids['jcode-serverless-genrolllegacy'] = self.pids.pop(older.stem)
        self.refused_before_switch('unknown live generation')
        self.assertNotIn(('start', self.new), self.events)
        self.assertNotIn(('stop', older.stem), self.events)

    def test_mobile_rechecks_restart_of_still_draining_gateway(self):
        self.mobile()
        older = self.peer('68b504192', 27, 8801)
        self.peers += b',27:10027:8801:12:9027'
        self.on_enable = lambda: self.peer('68b504192', 29, 8801)
        self.refused_before_switch('pins changed')
        self.assertNotIn(('stop', older.stem), self.events)

    def test_mobile_rechecks_newly_started_gateway(self):
        self.mobile()
        self.on_enable = lambda: self.peer('68b504192', 27, 8801)
        self.refused_before_switch('pins changed')

    def test_mobile_rechecks_listener_even_when_pid_unchanged(self):
        self.mobile()

        def rebind():
            fd = self.r.PROC / '31/fd/12'
            fd.unlink()
            fd.symlink_to('socket:[9200]')
            self.listeners[8803] = self.listeners[8803].replace('ino:9031', 'ino:9200')

        self.on_enable = rebind
        self.refused_before_switch('pins changed')

    def test_mobile_rechecks_candidate_before_exposure(self):
        self.mobile()
        self.on_enable = lambda: self.pids.update({self.new: '33'})
        self.refused_before_switch('gateway changed', retained=True)
        self.reset_retained_fixture()
        self.on_enable = lambda: self.listeners.update({8804: self.listeners[8803]})
        self.refused_before_switch('not a private gateway listener', retained=True)

    def test_mobile_lost_owner_capability_restores_pre_owner_route(self):
        self.mobile()

        def lose_owner(port, path, *args):
            if port == 8788 and self.draining and path == '/health':
                self.caps.remove('mobile.owner.v1')
            return self.request(port, path, *args)

        self.r.request = lose_owner
        with self.assertRaisesRegex(self.r.Refused, 'capabilities'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertFalse(self.draining)
        self.assertTrue(self.candidate_draining)
        self.assertIn('/v1/admin/undrain', self.events)
        self.assertNotIn(('stop', self.new), self.events)
        self.assertNotIn(('stop', self.old), self.events)

    def test_rollback_only_allows_resume_routes_verified_on_restored_front(self):
        self.upgrade()
        self.old_caps.append('handoff.workspace.v1')
        self.caps.extend(['handoff.workspace.v1', 'handoff.mobile.v1'])
        self.broken = 2
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertEqual(self.posts, [
            (8803, '/v1/admin/drain', dict(self.runtimes[8804], handoffs=sorted(self.r.RESUME_ROUTES))),
            (8803, '/v1/admin/undrain', None),
            (8804, '/v1/admin/drain', dict(self.runtimes[8803], handoffs=['handoff.workspace.v1']))])

    def test_resume_routes_are_not_taken_from_runtime_fields(self):
        self.upgrade()
        self.runtimes[8804]['handoffs'] = ['handoff.mobile.v1']
        self.refused_before_switch('invalid gateway runtime', retained=True)

    def test_changed_candidate_resume_route_prevents_both_handoffs(self):
        self.upgrade()
        self.caps.append('handoff.mobile.v1')
        self.on_enable = lambda: self.caps.remove('handoff.mobile.v1')
        with self.assertRaisesRegex(self.r.Refused, 'runtime changed'):
            self.roll()
        self.assertEqual(self.posts, [])

    def test_runtime_drain_targets_verified_front_at_protocol_boundary(self):
        self.upgrade()
        self.runtimes[8804].update(min_protocol=2, protocol=3)
        self.roll()
        self.assertEqual(self.posts, [(8803, '/v1/admin/drain', self.runtimes[8804])])
        self.assertLess(self.events.index('candidate status'), self.events.index('/v1/admin/drain'))

    def test_runtime_first_upgrade_requires_v1_and_keeps_both_drains_empty(self):
        self.upgrade(legacy=True)
        self.runtimes[8804]['min_protocol'] = 2
        self.refused_before_switch('incompatible gateway protocols')
        self.assertNotIn(('enable', self.new), self.events)
        self.runtimes[8804]['min_protocol'] = 1
        self.broken = 2
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertEqual(self.posts, [(8803, '/v1/admin/drain', None),
                                      (8803, '/v1/admin/undrain', None),
                                      (8804, '/v1/admin/drain', None)])

    def test_runtime_needs_bridge_before_switch(self):
        self.upgrade()
        self.runtimes[8804].update(min_protocol=3, protocol=3)
        self.refused_before_switch('incompatible gateway protocols')
        self.runtimes[8804].update(min_protocol=1, protocol=1)
        self.runtimes[8803]['min_protocol'] = 2
        self.refused_before_switch('incompatible gateway protocols')
        self.runtimes[8804].update(protocol=2, checkpoint=2)
        self.refused_before_switch('incompatible gateway checkpoints')
        self.assertNotIn(('enable', self.new), self.events)
        self.assertEqual(self.posts, [])

    def test_runtime_cannot_drop_previous_capability(self):
        self.upgrade()
        self.caps.remove('runtime.upgrade.v1')
        self.refused_before_switch('capabilities', retained=True)
        self.assertNotIn(('enable', self.new), self.events)
        self.assertEqual(self.posts, [])

    def test_runtime_requires_authenticated_identity_and_valid_u16s(self):
        self.upgrade()
        good = self.runtimes[8804]
        for bad in (None, {}, dict(good, extra=True), dict(good, revision=self.previous),
                    dict(good, semver='1.2.3'), dict(good, semver=9), dict(good, protocol=True),
                    dict(good, protocol=65536), dict(good, min_protocol=0), dict(good, min_protocol=3),
                    dict(good, checkpoint=1.0), dict(good, checkpoint='1')):
            with self.subTest(runtime=bad):
                self.runtimes[8804] = bad
                self.refused_before_switch('invalid gateway runtime', retained=True)
                self.reset_retained_fixture()
        self.semvers.pop(8803)
        self.refused_before_switch('invalid gateway runtime')
        self.assertNotIn(('start', self.new), self.events)
        self.assertEqual(self.posts, [])

    def test_runtime_changed_on_front_never_drains_either_generation(self):
        self.upgrade()
        self.on_enable = lambda: self.runtimes[8804].update(protocol=3)
        with self.assertRaisesRegex(self.r.Refused, 'runtime changed'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertEqual(self.posts, [])

    def test_runtime_changed_on_restored_front_never_drains_candidate(self):
        self.upgrade()
        self.broken = 1

        def changed(port, path, *args):
            if port == 8788 and self.active == 8803:
                self.runtimes[8803]['protocol'] = 3
            return self.request(port, path, *args)

        self.r.request = changed
        with self.assertRaisesRegex(self.r.Refused, 'runtime changed'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertEqual(self.posts, [])

    def test_runtime_wrong_target_echo_rolls_back_without_retry(self):
        self.upgrade()

        def mismatch(port, path, *args):
            result = self.request(port, path, *args)
            if port == 8803 and path == '/v1/admin/drain':
                return 200, json.dumps(dict(draining=True, target=dict(self.runtimes[8804], checkpoint=True)))
            return result

        self.r.request = mismatch
        with self.assertRaisesRegex(self.r.Refused, 'drain target mismatch'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertEqual(self.posts, [(8803, '/v1/admin/drain', self.runtimes[8804]),
                                      (8803, '/v1/admin/undrain', None),
                                      (8804, '/v1/admin/drain', self.runtimes[8803])])

    def test_legacy(self):
        self.old_caps = ['exact_route.v1']
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertNotIn('/v1/admin/drain', self.events)

    def test_unguarded_handoff_finishes_on_original_gateway(self):
        self.old_caps = ['exact_route.v1', 'handoff.v1']
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertNotIn('/v1/admin/drain', self.events)
        self.assertNotIn(('stop', self.old), self.events)

    def test_unguarded_candidate_rejected_even_on_first_upgrade(self):
        self.old_caps = self.caps = ['exact_route.v1', 'handoff.v1']
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn(('enable', self.new), self.events)

    def test_grant_guard_alone_does_not_make_a_sender_delivery_safe(self):
        self.old_caps.remove('handoff.delivery.v1')
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertNotIn('/v1/admin/drain', self.events)
        self.assertNotIn(('stop', self.old), self.events)

    def test_candidate_must_support_delivery_guard_even_on_first_upgrade(self):
        self.old_caps.remove('handoff.delivery.v1')
        self.caps.remove('handoff.delivery.v1')
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn(('enable', self.new), self.events)

    def test_refuse_unsafe_candidate(self):
        for key, invalid in [('caps', ['exact_route.v1']), ('caps', dict.fromkeys(self.caps)),
                             ('allow_anon', True), ('resumed', False),
                             ('recovery', b'on'), ('peers', b'27:1234:8801:12:9027'), ('resumed', 1)]:
            with self.subTest(key=key):
                saved = getattr(self, key)
                setattr(self, key, invalid)
                with self.assertRaises(self.r.Refused):
                    self.roll()
                setattr(self, key, saved)
                self.assertNotIn(('enable', self.new), self.events)
                self.assert_private_retained()
                self.reset_retained_fixture()

    def test_wrong_approval(self):
        with self.assertRaises(self.r.Refused):
            self.r.roll('111111111', '123456789')
        self.r.verify_release.assert_not_called()

    def test_rollback_before_drain(self):
        self.broken = 1
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn('/v1/admin/drain', self.events)
        self.assertTrue(self.candidate_draining)
        self.assertNotIn(('stop', self.new), self.events)

    def test_failed_start_with_live_redirect(self):
        self.partial = True
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn(('stop', self.new), self.events)

    def test_failed_readiness_before_redirect(self):
        self.unready = True
        with self.assertRaisesRegex(self.r.Refused, 'switch readiness timed out'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn('/v1/admin/drain', self.events)
        self.assertIn(('disable', '--now', self.new + '-switch'), self.events)
        self.assertIn(('disable', self.new), self.events)

    def test_existing_unit_is_never_overwritten(self):
        path = self.r.SYSTEMD / f'{self.new}.service'
        path.write_text('existing gateway')
        with self.assertRaises(FileExistsError):
            self.roll()
        self.assertEqual(path.read_text(), 'existing gateway')
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_after_drain(self):
        self.upgrade()
        self.broken = 2
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertFalse(self.guard.parent.exists())
        self.assertEqual(self.active, 8803)
        self.assertIn('/v1/admin/undrain', self.events)
        self.assertTrue(self.candidate_draining)
        self.assertLess(self.events.index('restored status'),
                        self.events.index(('candidate', '/v1/admin/drain')))
        self.assertEqual(self.posts, [(8803, '/v1/admin/drain', self.runtimes[8804]),
                                      (8803, '/v1/admin/undrain', None),
                                      (8804, '/v1/admin/drain', self.runtimes[8803])])
        self.assertNotIn(('stop', self.old), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_never_drains_candidate_before_front_verification(self):
        self.broken = 2

        def failed_front(port, path, token=None, *args):
            if port == 8788 and self.active == 8803 and path == '/v1/admin/status' and token:
                return 503, b''
            return self.request(port, path, token, *args)

        self.r.request = failed_front
        with self.assertRaisesRegex(self.r.Refused, 'admin authentication failed'):
            self.roll()
        self.assertNotIn(('candidate', '/v1/admin/drain'), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_never_drains_a_replacement_candidate(self):
        self.upgrade()
        self.broken = 1

        def restart(port, path, *args):
            result = self.request(port, path, *args)
            if 'restored status' in self.events:
                self.pids[self.new] = '33'
            return result

        self.r.request = restart
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertIn('restored status', self.events)
        self.assertNotIn(('candidate', '/v1/admin/drain'), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_never_hands_work_to_legacy_front(self):
        self.old_caps = ['exact_route.v1']
        self.broken = 1
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertNotIn(('candidate', '/v1/admin/drain'), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_never_drains_candidate_if_route_changes_after_status(self):
        self.broken = 1

        def reroute(port, path, *args):
            result = self.request(port, path, *args)
            if 'restored status' in self.events:
                self.active = 8804
            return result

        self.r.request = reroute
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertIn('restored status', self.events)
        self.assertNotIn(('candidate', '/v1/admin/drain'), self.events)
        self.assertNotIn(('stop', self.new), self.events)

    def test_rollback_lost_candidate_drain_ack_does_not_retry_or_hide_failure(self):
        self.upgrade()
        self.broken = 2

        def lost_ack(port, path, *args):
            result = self.request(port, path, *args)
            if port == 8804 and path == '/v1/admin/drain':
                raise TimeoutError
            return result

        self.r.request = lost_ack
        with self.assertRaisesRegex(self.r.Refused, 'health check failed'):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertFalse(self.draining)
        self.assertEqual(self.events.count(('candidate', '/v1/admin/drain')), 1)
        self.assertNotIn(('stop', self.new), self.events)


if __name__ == '__main__':
    unittest.main()
