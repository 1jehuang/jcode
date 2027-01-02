"""Check the finite interface separately from the compiler and production code."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import bridge


class BridgeTests(unittest.TestCase):
    def test_exact_interface(self):
        source = Path(__file__).with_name('Gates.form').read_text()
        self.assertEqual(bridge.signatures(source), {
            'Account': ['present', 'remote', 'same_owner'],
            'Turn': ['same_request', 'same_owner', 'same_session'],
            'Active': ['live', 'remote', 'before_expiry'],
            'Renew': ['active', 'authenticated', 'extends'],
            'Selection': ['active', 'env', 'current'],
            'Device': ['active', 'scope', 'connected'],
            'Guest': ['active', 'same_owner', 'same_session'],
            'Source': ['loopback', 'present'],
            'Git': ['eligible', 'same_command', 'same_address'],
            'Bound': ['turn_pin', 'target_pin', 'guard'],
        })
        for invalid in (source * 2, source.replace('def wsSource', 'def absent')):
            with self.assertRaises(RuntimeError):
                bridge.signatures(invalid)

    def test_evaluator_requires_exact_constructor_output(self):
        output = '(cons zero (cons (succ zero) nil))\n'
        self.assertEqual(bridge.decode(output, 2), [False, True])
        for text, n in [(output, 1), (output[:-3], 2), (output * 2, 2), ('eval: fuel', 2)]:
            with self.assertRaises(RuntimeError):
                bridge.decode(text, n)

    def test_export_never_discards_extra_qualifying_rows(self):
        for results in [(False, False), (True, True)]:
            with self.assertRaises(RuntimeError):
                bridge.render({'Git': ['a']}, {'Git': [((b,), r) for b, r in enumerate(results)]})

    def test_all_backends_require_fresh_bindings(self):
        with tempfile.TemporaryDirectory() as d, patch.object(bridge, 'ROOT', Path(d)):
            root = Path(d)
            for sub in ('kani', 'hosted', 'tla'):
                (root / sub).mkdir()
            (root / 'Gates.form').write_bytes(Path(__file__).with_name('Gates.form').read_bytes())
            # Simulate the current table. The real CI job separately requires
            # checking every answer with Form before allowing this rendering.
            def decide(_, calls):
                return ['no' not in call.split() for call in calls]

            with (patch.object(bridge, 'decisions', decide),
                  patch.object(bridge, 'certify') as cert, patch('builtins.print')):
                hashes, count = bridge.export(root / 'form', None, write=True)
                cert.assert_called_once()
                self.assertEqual(count, 76)
                self.assertCountEqual(hashes, ['kani/form_gates.rs', 'hosted/form_gates.py',
                                                'tla/WorkspaceGates.tla'])
                for name in hashes:
                    target = root / name
                    data = target.read_bytes()
                    target.write_bytes(data + b' ')
                    with self.assertRaisesRegex(RuntimeError, 'stale'):
                        bridge.export(root / 'form', None)
                    self.assertEqual(target.read_bytes(), data + b' ')
                    target.write_bytes(data)
