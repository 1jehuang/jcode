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
        self.releases = self.root / 'opt/jcode-serverless/releases'
        self.local = self.root / 'usr/local'
        self.proc = self.root / 'proc/123'
        for path in (self.units, self.releases, self.proc, self.local / 'bin',
                     self.local / 'sbin', self.local / 'libexec', self.root / 'run'):
            path.mkdir(parents=True)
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

    def retire(self, dry=False, success=True):
        source = Path(__file__).with_name('jcode-serverless-retire').read_text()
        for prefix in ('/etc/systemd', '/opt/jcode-serverless', '/usr/local', '/proc', '/run/'):
            source = source.replace(prefix, str(self.root) + prefix)
        # Stub host commands and only the authenticated drain probe.
        stubs = '''
iptables() { echo '--dport 8788 --to-ports 9901'; }
ss() { :; }
python3() {
    if [[ $3 == *.service ]]; then cat >/dev/null; else command python3 "$@"; fi
}
systemctl() {
    case "$1" in
        list-units) [[ $2 == *switch* ]] || echo jcode-serverless-old.service ;;
        cat) cat "$SYSTEMD/$2" ;;
        show) echo @1 ;;
    esac
}
'''
        result = subprocess.run(['bash'], input=stubs + source, text=True, capture_output=True,
                                env={'PATH': '/usr/bin:/bin', 'DRY_RUN': str(int(dry))})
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


if __name__ == '__main__':
    unittest.main()
