"""Verify hosted MIR, then require independent semantic and unsupported-op failures."""
from pathlib import Path
import subprocess
import sys

bridge, capture = sys.argv[1:]
text = Path(capture).read_text()
if text.count('FORM_BEGIN\n') != 1 or text.count('\nFORM_END') != 1:
    sys.exit('expected exactly one complete hosted MIR export')
mir = text.split('FORM_BEGIN\n')[1].split('\nFORM_END')[0]
cmd = [sys.executable, bridge, capture, '--contract', str(Path(__file__).with_name('Policy.lean.in'))]
for name in ('owns_session', 'credential_key', 'turn_key', 'session_parts'):
    cmd += ['--function', name]
Path(capture).write_text(mir)
subprocess.run(cmd, check=True)
for old, new, diagnostic in [
    ('_7 = &_3;', '_7 = &_1;', 'unsolved goals'),
    ('_7 = &_3;', '_7 = unknown(_3);', 'open statement'),
]:
    prefix, body = mir.split('fn owns_session(', 1)
    if old not in body.split('\n}', 1)[0]:
        sys.exit('ownership MIR changed: update mutation controls')
    Path(capture).write_text(prefix + 'fn owns_session(' + body.replace(old, new, 1))
    run = subprocess.run(cmd, capture_output=True, text=True)
    if run.returncode == 0 or diagnostic not in run.stdout + run.stderr:
        sys.exit('unexpected mutation result: ' + run.stdout + run.stderr)
    print('REJECTED', new, flush=True)
