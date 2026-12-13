"""Run pinned Kani against the real hosted policy, failing on absent proofs."""
import argparse
from pathlib import Path
import subprocess
import tempfile
import os

from check import KANI_VERSION, ROOT

HARNESSES = ('hosted_namespace_is_safe', 'hosted_session_component_is_safe',
             'hosted_routes_do_not_alias',
             'hosted_worker_keys_preserve_scope', 'hosted_handoff_only_consumes_owned_state',
             'hosted_worker_routes_are_private', 'hosted_worker_namespace_is_recognized',
             'hosted_inflight_calls_are_session_scoped', 'hosted_background_ownership')


def run(out):
    version = subprocess.check_output(['kani', '--version'], text=True)
    if f'Kani Rust Verifier {KANI_VERSION} ' not in version:
        raise RuntimeError(version)
    for name in HARNESSES:
        proc = subprocess.run(['kani', str(ROOT / 'verification/kani/isolation.rs'),
                               '--target-dir', str(out / 'build'), '--output-format', 'terse',
                               '--harness', name, '--exact'], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True, timeout=420)
        (out / f'{name}.log').write_text(proc.stdout)
        if (proc.returncode or f'Checking harness {name}...' not in proc.stdout
                or proc.stdout.count('VERIFICATION:- SUCCESSFUL') != 1
                or 'VERIFICATION:- FAILED' in proc.stdout):
            raise RuntimeError(proc.stdout)
        print('PASS:', name, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifacts', type=Path)
    args = parser.parse_args()
    dest = args.artifacts or Path(tempfile.mkdtemp(dir=os.getenv('JCODE_SCRATCH_DIR')))
    dest.mkdir(parents=True, exist_ok=True)
    print('Artifacts:', dest, flush=True)
    run(dest)
