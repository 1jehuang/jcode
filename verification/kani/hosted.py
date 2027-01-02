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
ACCESS = Path('crates/jcode-serverless/src/gateway/workspace_access.rs')
ACCOUNT = 'hosted_account_matches_verified_remote'
DEVICE = 'hosted_device_requires_current_selection'
RENEW = 'hosted_device_renewal_requires_live_owner'
RENEW_RULE = 'only a freshly verified live owner gains one bounded device lease'
GIT = 'hosted_git_needs_own_live_guest'
SOURCE = 'hosted_git_source_is_independent'
TURN = 'hosted_device_turns_are_scoped'
FRAME = 'hosted_device_frames_are_scoped'
WORKSPACE = (TURN, FRAME, ACCOUNT, DEVICE, RENEW, SOURCE, GIT)
HARNESSES = ('hosted_namespace_is_safe', 'hosted_session_component_is_safe',
             'hosted_routes_do_not_alias',
             'hosted_worker_keys_preserve_scope', 'hosted_handoff_only_consumes_owned_state',
             'hosted_worker_routes_are_private', 'hosted_worker_namespace_is_recognized',
             'hosted_inflight_calls_are_session_scoped', 'hosted_background_ownership') + WORKSPACE
MUTATIONS = (
    ('foreign-turn', SCOPE, 'owner != tenant || ', '', TURN,
     'device turn requires same remote owner'),
    ('foreign-frame', SCOPE, 'session.strip_prefix(owner)', 'session.get(owner.len()..)', FRAME,
     'device frame requires same remote owner'),
    ('legacy-turn-upgrade', SCOPE, 'matches!(self, Self::Owner)',
     'matches!(self, Self::Owner | Self::AllMobile)', TURN,
     'device turn respects provenance and scope'),
    ('legacy-frame-upgrade', SCOPE, '.strip_prefix("::mobile::")',
     '.strip_prefix("::mobile::").or_else(|| route.strip_prefix("::owner::mobile::"))', FRAME,
     'device frame requires exact scope namespace'),
    ('unverified-account', ACCESS, 'verified == Some(expected)', 'true', ACCOUNT,
     'both account checks require the authenticated remote tenant'),
    ('different-turn', ACCESS, 'same_request && ', '', DEVICE,
     'turn identity includes request, tenant and session'),
    ('missing-env', ACCESS, 'env_allowed && ', '', DEVICE,
     'selection requires the current live env permit'),
    ('expired-grant', ACCESS, 'now < self.expires', 'now <= self.expires', DEVICE,
     'selection requires the current live env permit'),
    ('renew-lapsed', ACCESS, 'self.active(now) && authenticated', 'authenticated', RENEW, RENEW_RULE),
    ('renew-foreign', ACCESS, 'authenticated(self.tenant, verified)', 'true', RENEW, RENEW_RULE),
    ('renew-overflow', ACCESS, 'now.checked_add(GRANT_TTL_SECS)?',
     'now.saturating_add(GRANT_TTL_SECS)', RENEW, RENEW_RULE),
    ('disconnected-device', ACCESS, 'connected && ', '', DEVICE,
     'dispatch requires both leases and scope'),
    ('wrong-guest-tenant', ACCESS, 'self.session, guest_owner, guest_session',
     'self.session, self.tenant, guest_session', GIT,
     'Git issuance requires a live matching tenant and session'),
    ('wrong-guest-session', ACCESS, 'self.session, guest_owner, guest_session',
     'self.session, guest_owner, self.session', GIT,
     'Git issuance requires a live matching tenant and session'),
    ('closed-turn', ACCESS, 'self.live && ', '', GIT,
     'Git issuance requires a live matching tenant and session'),
    ('untrusted-peer', ACCESS, 'peer != IpAddr::V4(Ipv4Addr::LOCALHOST)', 'false', SOURCE,
     'only the local ingress can attest a source'),
    ('bearer-only', ACCESS, 'observed == Some(guest.address)', 'true', GIT,
     'Git release requires the original command and independent guest address'),
    ('replaced-command', ACCESS, 'same_command\n            && ', '', GIT,
     'Git release requires the original command and independent guest address'),
)


def make_mutant(root, site, old, new):
    """Keep production untouched and compile the same harness and companion modules."""
    for path in (HARNESS, HARNESS.with_name('form_gates.rs'), SCOPE, ACCESS,
                 'crates/jcode-serverless/src/isolation.rs',
                 'crates/jcode-app-core/src/tool/remote_exec/policy.rs',
                 'crates/jcode-app-core/src/tool/inflight/key.rs',
                 'crates/jcode-base/src/background/ownership.rs'):
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / path, root / path)
    source = (root / site).read_text()
    if source.count(old) != 1:
        raise RuntimeError(f'Expected exactly one mutation site: {old!r}')
    (root / site).write_text(source.replace(old, new, 1))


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


def run(out, workspace_only=False):
    version = subprocess.check_output(['kani', '--version'], text=True)
    if f'Kani Rust Verifier {KANI_VERSION} ' not in version:
        raise RuntimeError(version)
    selected = WORKSPACE if workspace_only else HARNESSES
    for name in selected:
        verify(ROOT, out, name, name)
    for name, site, old, new, harness, failure in MUTATIONS:
        if harness not in selected:
            continue
        with tempfile.TemporaryDirectory(dir=out) as temp:
            make_mutant(Path(temp), site, old, new)
            verify(Path(temp), out, name, harness, failure)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifacts', type=Path)
    parser.add_argument('--workspace-only', action='store_true',
                        help='Check owner-device and GitHub policies plus their fault controls')
    args = parser.parse_args()
    dest = args.artifacts or Path(tempfile.mkdtemp(dir=os.getenv('JCODE_SCRATCH_DIR')))
    dest.mkdir(parents=True, exist_ok=True)
    print('Artifacts:', dest, flush=True)
    run(dest, args.workspace_only)
