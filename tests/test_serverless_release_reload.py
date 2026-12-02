# Purpose: Validate the release-triggered serverless reload workflow without contacting a gateway.
"""Validate release-triggered serverless reload without contacting a gateway."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import textwrap
import unittest

WORKFLOW = Path(__file__).resolve().parents[1] / '.github/workflows/serverless-release-reload.yml'


class ServerlessReleaseReloadTests(unittest.TestCase):
    def test_secret_is_gated_at_step_not_job_scope(self):
        workflow = WORKFLOW.read_text()
        job, steps = workflow.split('    steps:\n', 1)
        self.assertNotIn('    if:', job)
        self.assertIn('      ADMIN_TOKEN: ${{ secrets.JCODE_SERVERLESS_ADMIN_TOKEN }}', job)
        self.assertIn("        if: ${{ env.ADMIN_TOKEN != '' }}", steps)
        self.assertIn('types: [published]', workflow)

    @unittest.skipUnless(shutil.which('actionlint'), 'actionlint not installed')
    def test_workflow_contexts_are_valid(self):
        result = subprocess.run(['actionlint', '-shellcheck=', str(WORKFLOW)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_reload_payload_is_json_encoded_without_shell_interpolation(self):
        script = textwrap.dedent(WORKFLOW.read_text().split('        run: |\n', 1)[1])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            curl = root / 'curl'
            curl.write_text('#!/usr/bin/env python3\nimport json, os, sys\n'
                            'from pathlib import Path\n'
                            'Path(os.environ["CALLS"]).write_text(json.dumps(sys.argv[1:]))\n')
            curl.chmod(0o755)
            tag = 'v1.2.3"\\\n$(touch must-not-exist)'
            calls = root / 'calls.json'
            env = {**os.environ, 'PATH': f'{root}:{os.environ["PATH"]}', 'CALLS': str(calls),
                   'RELEASE_TAG': tag, 'ADMIN_TOKEN': 'test-token', 'GATEWAY_URL': 'https://invalid.example'}
            result = subprocess.run(['bash', '-c', script], cwd=root, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            args = json.loads(calls.read_text())
            self.assertEqual(json.loads(args[args.index('-d') + 1]), {'release_tag': tag})
            self.assertIn('X-Jcode-Admin-Token: test-token', args)
            self.assertEqual(args[-1], 'https://invalid.example/v1/admin/reload')
            self.assertFalse((root / 'must-not-exist').exists())


if __name__ == '__main__':
    unittest.main()
