"""Offline integration tests. No real service, network, process or firewall access."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
from pathlib import Path
import shlex
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock


class RollTest(unittest.TestCase):
    def setUp(self):
        loader = SourceFileLoader('roll', str(Path(__file__).with_name('jcode-serverless-roll')))
        r = self.r = module_from_spec(spec_from_loader('roll', loader))
        loader.exec_module(r)
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        r.SYSTEMD = r.LIBEXEC = root
        self.old = 'jcode-serverless-gen20261212clock'
        self.new = 'jcode-serverless-genroll123456789'
        (root / f'{self.old}.service').write_text(
            '[Service]\nExecStart=/opt/jcode-serverless/releases/gen-abcdef123/jcode '
            'gateway --bind 127.0.0.1:8803\n')
        (root / f'{self.old}-switch.service').write_text(
            f'[Unit]\nRequires={self.old}.service\nAfter={self.old}.service\n'
            f'[Service]\nExecStart={root}/{self.old}-switch\n')
        (root / f'{self.old}-switch').write_text('# mock --to-ports 8803\n')
        self.events = []
        self.active = 8803
        self.draining = self.allow_anon = False
        self.recovery = b'off'
        self.caps = ['exact_route.v1', 'handoff.v1', 'handoff.guarded.v1', 'handoff.delivery.v1']
        self.old_caps = self.caps.copy()
        self.broken = 0
        self.unready = self.partial = False
        self.resumed = 0
        r.run = self.command
        r.verify_release = Mock()
        r.environ = lambda pid: ({b'JCODE_ADMIN_TOKEN': b'private'} if pid == '31' else
                                  {b'JCODE_SERVERLESS_RECOVER_INFLIGHT': self.recovery})
        r.request = self.request

    def command(self, exe, *args):
        if exe == 'ss':
            port = int(args[-1].split(':')[-1])
            if args[0] == '-Hlnt':
                return ''
            return f'LISTEN 0 128 127.0.0.1:{port} 0.0.0.0:* pid={31 if port == 8803 else 32},'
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
        if args[0] == 'show' and args[2] == 'MainPID':
            return '31' if args[-1] == self.old else '32'
        if args == ('enable', '--now', self.new + '-switch'):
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

    def request(self, port, path, token=None, method='GET'):
        if port == 8788:
            port = self.active
            if path == '/health' and port == 8804:
                self.broken -= 1
                if self.broken == 0:
                    return 503, b'{}'
        if path == '/health':
            caps = self.caps if port == 8804 else self.old_caps
            return 200, json.dumps(dict(ok=True, capabilities=caps))
        if token is None:
            return (200 if port == 8804 and self.allow_anon else 401), b''
        self.assertEqual(token, b'private')
        if path == '/v1/admin/status':
            return 200, json.dumps(dict(ok=True, version='abcdef123' if port == 8803 else '123456789',
                                        resumed_on_boot=self.resumed, draining=port == 8803 and self.draining))
        self.assertEqual((port, method), (8803, 'POST'))
        self.assertIn(path, ('/v1/admin/drain', '/v1/admin/undrain'))
        self.events.append(path)
        if 'handoff.v1' not in self.old_caps:
            return 404, b''
        self.draining = path.endswith('/drain')
        return 200, json.dumps(dict(draining=self.draining))

    def roll(self):
        self.r.roll('abcdef123', '123456789')

    def test_switch_and_next_template(self):
        self.roll()
        self.assertEqual(self.active, 8804)
        self.assertTrue(self.draining)
        self.assertNotIn(('stop', self.old), self.events)
        service = (self.r.SYSTEMD / f'{self.new}.service').read_text()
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

    def test_live_wrapped_service(self):
        path = self.r.SYSTEMD / f'{self.old}.service'
        path.write_text(path.read_text().replace('ExecStart=',
            'ExecStart=/usr/bin/env JCODE_SERVERLESS_RECOVER_INFLIGHT=off '
            'JCODE_HOME=/var/lib/jcode-serverless-parity/runtime-home TMPDIR=/var/lib/jcode-serverless-parity/tmp '))
        self.roll()
        files = self.r.templates(self.new, 'jcode-serverless-genroll987654321', 8804, 8805,
                                 '987654321', '123456789')
        self.assertEqual(files[0][1].count('JCODE_HOME='), 1)
        self.assertIn('JCODE_RUNTIME_VERSION=987654321', files[0][1])
        self.assertIn('TMPDIR=/var/lib/jcode-serverless-parity/tmp', files[0][1])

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
        for key, invalid in [('caps', ['exact_route.v1']), ('allow_anon', True),
                             ('recovery', b'on'), ('resumed', 1)]:
            with self.subTest(key=key):
                saved = getattr(self, key)
                setattr(self, key, invalid)
                with self.assertRaises(self.r.Refused):
                    self.roll()
                setattr(self, key, saved)
                self.assertNotIn(('enable', self.new), self.events)
                self.assertFalse((self.r.SYSTEMD / f'{self.new}.service').exists())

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
        self.broken = 2
        with self.assertRaises(self.r.Refused):
            self.roll()
        self.assertEqual(self.active, 8803)
        self.assertIn('/v1/admin/undrain', self.events)
        self.assertNotIn(('stop', self.new), self.events)


if __name__ == '__main__':
    unittest.main()
