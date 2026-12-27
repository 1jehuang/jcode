"""Run pinned Kani against the real hosted policy, failing on absent proofs."""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile
import os

from check import KANI_VERSION, ROOT, expected_counterexample

HARNESS = Path('verification/kani/isolation.rs')
SCOPE = Path('crates/jcode-serverless/src/gateway/mobile_device/scope.rs')
TURN = 'hosted_device_turns_are_scoped'
FRAME = 'hosted_device_frames_are_scoped'
HARNESSES = ('hosted_namespace_is_safe', 'hosted_session_component_is_safe',
             'hosted_routes_do_not_alias',
             'hosted_worker_keys_preserve_scope', 'hosted_handoff_only_consumes_owned_state',
             'hosted_worker_routes_are_private', 'hosted_worker_namespace_is_recognized',
             'hosted_inflight_calls_are_session_scoped', 'hosted_background_ownership',
             TURN, FRAME)
MUTATIONS = (
    ('foreign-turn', 'owner != tenant || ', '', TURN,
     'device turn requires same remote owner'),
    ('foreign-frame', 'session.strip_prefix(owner)', 'session.get(owner.len()..)', FRAME,
     'device frame requires same remote owner'),
    ('legacy-turn-upgrade', 'matches!(self, Self::Owner)',
     'matches!(self, Self::Owner | Self::AllMobile)', TURN,
     'device turn respects provenance and scope'),
    ('legacy-frame-upgrade', '.strip_prefix("::mobile::")',
     '.strip_prefix("::mobile::").or_else(|| route.strip_prefix("::owner::mobile::"))', FRAME,
     'device frame requires exact scope namespace'),
)


def make_mutant(root, old, new):
    """Keep production untouched and compile the same harness and companion modules."""
    for path in (HARNESS, SCOPE, 'crates/jcode-serverless/src/isolation.rs',
                 'crates/jcode-app-core/src/tool/remote_exec/policy.rs',
                 'crates/jcode-app-core/src/tool/inflight/key.rs',
                 'crates/jcode-base/src/background/ownership.rs'):
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / path, root / path)
    source = (root / SCOPE).read_text()
    if source.count(old) != 1:
        raise RuntimeError(f'Expected exactly one mutation site: {old!r}')
    (root / SCOPE).write_text(source.replace(old, new, 1))


def verify(root, out, name, harness, failure=None):
    target = (root if failure else out) / 'build'
    proc = subprocess.run(['kani', str(root / HARNESS), '--target-dir', str(target),
                           '--output-format', 'regular' if failure else 'terse',
                           '--harness', harness, '--exact'], stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, text=True, timeout=420)
    (out / f'{name}.log').write_text(proc.stdout)
    if failure:
        ok = (proc.returncode == 1 and proc.stdout.count('VERIFICATION:- FAILED') == 1
              and 'VERIFICATION:- SUCCESSFUL' not in proc.stdout
              and expected_counterexample(proc.stdout, failure))
    else:
        ok = (proc.returncode == 0 and proc.stdout.count('VERIFICATION:- SUCCESSFUL') == 1
              and 'VERIFICATION:- FAILED' not in proc.stdout)
    if (not ok or proc.stdout.count('Checking harness ') != 1
            or f'Checking harness {harness}...' not in proc.stdout):
        raise RuntimeError(f'{name}: unexpected verdict\n{proc.stdout}')
    print('PASS:', f'rejected {name} at {failure!r}' if failure else name, flush=True)


def run(out):
    version = subprocess.check_output(['kani', '--version'], text=True)
    if f'Kani Rust Verifier {KANI_VERSION} ' not in version:
        raise RuntimeError(version)
    for name in HARNESSES:
        verify(ROOT, out, name, name)
    for name, old, new, harness, failure in MUTATIONS:
        with tempfile.TemporaryDirectory(dir=out) as temp:
            make_mutant(Path(temp), old, new)
            verify(Path(temp), out, name, harness, failure)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifacts', type=Path)
    args = parser.parse_args()
    dest = args.artifacts or Path(tempfile.mkdtemp(dir=os.getenv('JCODE_SCRATCH_DIR')))
    dest.mkdir(parents=True, exist_ok=True)
    print('Artifacts:', dest, flush=True)
    run(dest)
