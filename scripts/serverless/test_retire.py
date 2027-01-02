import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class Retirement(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.units = self.root / 'etc/systemd/system'
        self.runtime = self.root / 'run/systemd/system'
        self.releases = self.root / 'opt/jcode-serverless/releases'
        self.local = self.root / 'usr/local'
        self.proc = self.root / 'proc/123'
        for path in (self.units, self.releases, self.proc, self.local / 'bin',
                     self.local / 'sbin', self.local / 'libexec', self.runtime):
            path.mkdir(parents=True)
        (self.proc / 'fd').mkdir()
        (self.proc / 'environ').write_bytes(b'JCODE_ADMIN_TOKEN=test-only\0')
        self.status = dict(ok=True, active_turns=0, active_workers=[])
        self.gateway = self.release('gen-abcdef123', old=False)
        self.proxy = self.release('proxy-da73281de-1f2974cfbd62')
        self.orphan = self.release('gen-old')
        self.unit = self.units / 'jcode-serverless-old.service'
        self.unit.write_text(f'[Service]\nExecStart={self.gateway}/jcode --bind 127.0.0.1:9900\n')
        self.drop = self.units / 'jcode-auth-proxy-parity.service.d/90-provider-da73281de.conf'
        self.drop.parent.mkdir()

    def release(self, name, old=True):
        path = self.releases / name
        path.mkdir()
        for binary in ('jcode', 'jcode-auth-proxy'):
            (path / binary).touch()
        if old:
            os.utime(path, (1, 1))
        return path

    def retire(self, dry=False, success=True, overrides=''):
        source = Path(__file__).with_name('jcode-serverless-retire').read_text()
        for prefix in ('/etc/systemd', '/opt/jcode-serverless', '/usr/local', '/proc', '/run/'):
            source = source.replace(prefix, str(self.root) + prefix)
        # Exercise the drain decision itself, replacing only host commands and HTTP I/O.
        stubs = '''
iptables() { echo '-A OUTPUT -p tcp --dport 8788 -j REDIRECT --to-ports 9901'; }
ss() { :; }
python3() {
    if [[ $3 == *.service ]]; then
        command python3 -I -c '
import http.client, io, os, subprocess, sys
from unittest.mock import Mock
subprocess.check_output = Mock(return_value="123")
response = io.BytesIO(os.environ["STATUS"].encode())
response.status = 200
http.client.HTTPConnection = Mock()
http.client.HTTPConnection.return_value.getresponse.return_value = response
exec(sys.stdin.read())' "$3" "$4"
    else
        command python3 "$@"
    fi
}
systemctl() {
    case "$1" in
        list-units) [[ $2 == *switch* ]] || echo jcode-serverless-old.service ;;
        cat) cat "$SYSTEMD/$2" ;;
        show) echo @1 ;;
    esac
}
'''
        result = subprocess.run(['bash'], input=stubs + overrides + '\n' + source,
                                text=True, capture_output=True, timeout=10,
                                env={'PATH': '/usr/bin:/bin', 'DRY_RUN': str(int(dry)),
                                     'STATUS': json.dumps(self.status)})
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout

    def test_references(self):
        self.drop.write_text(f'[Service]\nExecStart=\nExecStart={self.proxy}/jcode-auth-proxy\n'
                             f'Environment=GATEWAY={self.gateway}/jcode\n')
        running = self.release('gen-running')
        (self.proc / 'exe').symlink_to(running / 'jcode')
        linked = self.release('parity-linked')
        link = self.local / 'sbin/current'
        link.symlink_to(os.path.relpath(linked / 'jcode', link.parent))
        data = self.release('unrelated')
        young = self.release('proxy-young', old=False)
        self.retire()
        self.assertFalse(self.unit.exists())
        self.assertFalse(self.orphan.exists())
        for path in (self.gateway, self.proxy, running, linked, data, young):
            self.assertTrue((path / 'jcode').exists(), path)

    def test_dry_then_remove(self):
        self.assertIn('would:', self.retire(dry=True))
        self.assertTrue(self.unit.exists() and self.orphan.exists())
        self.retire()
        self.assertFalse(self.gateway.exists() or self.orphan.exists() or self.proxy.exists())

    def test_incomplete_scan(self):
        self.drop.symlink_to(self.root / 'missing')
        self.retire(success=False)
        self.assertTrue(self.gateway.exists() and self.orphan.exists())

    def test_runtime_override_pins_stopped_proxy(self):
        drop = self.runtime / 'jcode-auth-proxy-parity.service.d/override.conf'
        drop.parent.mkdir()
        drop.write_text(f'[Service]\nExecStart=\nExecStart={self.proxy}/jcode-auth-proxy\n')
        self.retire()
        self.assertTrue(self.proxy.exists())
        self.assertFalse(self.orphan.exists())

    def test_bad_route_never_falls_back_to_an_older_rule(self):
        redirect = '-A OUTPUT -p tcp --dport 8788 -j REDIRECT --to-ports 9901'
        for listing in (':', f'echo "{redirect}"; return 1',
                        f'echo "-A OUTPUT -p tcp --dport 8788 -j RETURN"; echo "{redirect}"'):
            with self.subTest(listing=listing):
                self.retire(success=False, overrides=f'iptables() {{ {listing}; }}')
                self.assertTrue(self.unit.exists() and self.orphan.exists())

    def test_cannot_measure_connections(self):
        self.retire(overrides='ss() { return 1; }')
        self.assertTrue(self.unit.exists() and self.gateway.exists())

    def test_connected_device_blocks_retirement_even_with_idle_telemetry(self):
        self.retire(overrides='ss() { echo "0 0 127.0.0.1:9900 127.0.0.1:45678"; }')
        self.assertTrue(self.unit.exists() and self.gateway.exists())

    def test_forwarded_worker_survives_turn_completion_until_disconnect(self):
        # The worker's TCP socket still has the new front's port, not the owner's.
        self.status['active_workers'] = [dict(tenant_id='tenant', session_id='session')]
        self.assertIn('busy or unable to verify drain', self.retire())
        self.assertTrue(self.unit.exists() and self.gateway.exists())
        self.status['active_workers'] = []
        self.retire()
        self.assertFalse(self.unit.exists() or self.gateway.exists())

    def test_busy_or_unverifiable_status_blocks_retirement(self):
        idle = self.status
        for status in (dict(idle, active_turns=1), dict(idle, active_turns=False),
                       dict(idle, ok=False), dict(ok=True, active_turns=0),
                       dict(idle, active_workers=None), dict(idle, active_workers=0)):
            with self.subTest(status=status):
                self.status = status
                self.assertIn('busy or unable to verify drain', self.retire())
                self.assertTrue(self.unit.exists() and self.gateway.exists())

    def test_first_redirect_protects_live_gateway(self):
        output = self.retire(overrides='''
iptables() {
    echo '-P OUTPUT ACCEPT'
    echo '-A OUTPUT -p tcp --dport 8790 -j REDIRECT --to-ports 9901'
    echo '-A OUTPUT -d 127.0.0.1/32 -p tcp -m tcp --dport 8788 -m owner --uid-owner 999 -m comment --comment jcode-gen-old -j REDIRECT --to-ports 9900'
    echo '-A OUTPUT -p tcp --dport 8788 -j REDIRECT --to-ports 9901'
}
''')
        self.assertIn('current generation port: 9900', output)
        self.assertTrue(self.unit.exists() and self.gateway.exists())
        self.assertFalse(self.orphan.exists())

    def test_failed_disable_keeps_gateway_and_switch(self):
        switch = self.units / 'jcode-serverless-old-switch.service'
        script = self.local / 'libexec' / switch.stem
        script.write_text('iptables -j REDIRECT --to-ports 9900\n')
        switch.write_text(f'[Service]\nExecStart={script}\n')
        self.retire(overrides='''
systemctl() {
    case "$1" in
        list-units) [[ $2 == *switch* ]] || echo jcode-serverless-old.service ;;
        cat) cat "$SYSTEMD/$2" ;;
        show) echo @1 ;;
        disable) [[ $3 != *-switch.service ]] ;;
    esac
}
''')
        self.assertTrue(self.unit.exists() and self.gateway.exists())
        self.assertTrue(switch.exists() and script.exists())

    def test_failed_switch_is_not_orphaned_by_an_outage(self):
        switch = self.units / 'jcode-serverless-old-switch.service'
        script = self.local / 'libexec' / switch.stem
        script.touch()
        switch.write_text(f'[Service]\nExecStart={script} start\n')
        stub = '''
systemctl() {
    case "$1" in
        list-units) [[ $2 == *switch* ]] && echo jcode-serverless-old-switch.service ;;
        cat) cat "$SYSTEMD/$2" ;;
        is-active) return 3 ;;
        show) load_state ;;
    esac
}
'''
        self.retire(overrides=stub + 'load_state() { echo not-found; }')
        self.assertTrue(switch.exists() and script.exists())  # Not yet reloaded.
        self.unit.unlink()
        for state in ('echo loaded', 'echo not-found; return 1'):
            self.retire(overrides=stub + f'load_state() {{ {state}; }}')
            self.assertTrue(switch.exists() and script.exists())
        self.retire(overrides=stub + 'load_state() { echo not-found; }')
        self.assertFalse(switch.exists() or script.exists())


if __name__ == '__main__':
    unittest.main()
