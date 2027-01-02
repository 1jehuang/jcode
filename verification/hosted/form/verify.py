"""Check both tenant-access lifecycles with the native Form compiler."""

import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import bridge
import toolchain


HERE = Path(__file__).resolve().parent
MODULES = ('Gates', 'Registry', 'Projection', 'Search', 'Workspace', 'Access')
# Removing a theorem and its callers must not silently shrink the gate.
THEOREMS = """
first second pair nonzero pin_valid join present valid_pin revoked replacement changed unchanged
nil append projection projected_history observation interleaved
search_scope search_allowed search_solo
required rule account turn active renew selection device guest git bound source
at turn_pin target_pin stable across refresh laptop peer_owner upload guard upload_source upload_origin
change_in_trace dispatch_ok upload_ok no_implicit no_inherit no_reconnect no_owner_git wrong_peer
upload_cancelled ticket_reused receipt_key claim claim_ok no_second_claim
infer_join infer_cursor infer_next
""".split()

# Module, definition (not its proof), single change, required refutation.
FAULTS = {
    'foreign-inference': ('Workspace', 'wsInferJoin', '(beq source peer)', 'yes', 'ws_infer_join'),
    'wrong-inference': ('Workspace', 'wsInferJoin', '(beq job requested)', 'yes', 'ws_infer_join'),
    'parallel-inference': ('Workspace', 'wsInferJoin', 'andB detached', 'andB yes', 'ws_infer_join'),
    'expired-inference': ('Workspace', 'wsInferJoin', 'detached timely)', 'detached yes)', 'ws_infer_join'),
    'stale-ack': ('Workspace', 'wsInferCursor', '(leb acked after)', 'yes', 'ws_infer_cursor'),
    'future-ack': ('Workspace', 'wsInferCursor', '(leb after produced)', 'yes', 'ws_infer_cursor'),
    'duplicate-event': ('Workspace', 'wsInferNext', '(succ through)', 'through', 'ws_infer_next'),
    'unscoped-write': ('Projection', 'wsWrite', '(beq actor row)', 'yes', 'ws_projection'),
    'unbound-search': ('Search', 'wsSearchScope', 'andB bound', 'andB yes', 'ws_search_scope'),
    'foreign-search': ('Search', 'wsSearchScope', '(beq owner caller)', 'yes', 'ws_search_scope'),
    'stale-search': ('Search', 'wsSearchScope', '(beq session active)', 'yes', 'ws_search_scope'),
    'ambient-search': ('Search', 'wsSearch', '(rows owner)', 'ambient', 'ws_search_solo'),
    'wrong-owner': ('Registry', 'wsPin', '(beq (lsOwner s (wsSlot r)) owner)', 'yes', 'ws_pin_valid'),
    'name-not-pin': ('Registry', 'wsPin', '(beq (lsGen s (wsSlot r)) (wsGen r))', 'yes', 'ws_pin_valid'),
    'implicit-device': ('Workspace', 'wsLaptop', 'andB explicit', 'andB yes', 'ws_laptop'),
    'wrong-predecessor': ('Workspace', 'wsReceiptKey', '(beq origin previous)', 'yes', 'ws_receipt_key'),
    'wrong-chat': ('Workspace', 'wsReceiptKey', '(beq chat requested)', 'yes', 'ws_receipt_key'),
    'wrong-job': ('Workspace', 'wsReceiptKey', '(beq job query)', 'yes', 'ws_receipt_key'),
    'stale-claim': ('Workspace', 'wsClaim', 'andB oldLive', 'andB yes', 'ws_claim'),
    'expired-successor': ('Workspace', 'wsClaim', 'andB newLive', 'andB yes', 'ws_claim'),
    'repeated-claim': ('Workspace', 'wsClaim', 'andB unclaimed', 'andB yes', 'ws_claim'),
    'late-claim': ('Workspace', 'wsClaim', 'unclaimed inTime)', 'unclaimed yes)', 'ws_claim'),
    'late-refresh': ('Workspace', 'wsRefresh', 'live remote inTime)', 'live remote yes)', 'ws_refresh'),
    'unverified-renewal': ('Gates', 'wsRenew', 'andB authenticated', 'andB yes', 'ws_renew'),
    'omit-turn': ('Workspace', 'wsAt', '(wsPin s o turn)', 'yes', 'ws_at'),
    'old-snapshot': ('Workspace', 'wsAcross', 'wsAt t o', 'wsAt s o', 'ws_across'),
    'public-guest': ('Workspace', 'wsIssue', 'andB private', 'andB yes', 'ws_upload'),
    'untrusted-source': ('Gates', 'wsSource', 'andB loopback', 'andB yes', 'ws_source'),
    'wrong-address': ('Workspace', 'wsPeer', '(beq peer address)', 'yes', 'ws_peer_owner'),
    'old-command': ('Gates', 'wsGit', 'andB sameCommand', 'andB yes', 'ws_git'),
    'stale-liveness': ('Workspace', 'wsUpload', 'wsLookup stillLive', 'wsLookup live', 'ws_upload'),
}


def mutate(text, symbol, old, new):
    # Only the body of the named definition, never its specification theorem.
    sites = list(re.finditer(rf'^def {symbol} .*(?:\n[ \t].*)*', text, re.M))
    if len(sites) != 1 or sites[0][0].count(old) != 1 or old == new:
        raise RuntimeError(f'Expected one mutation site in {symbol}: {old!r}')
    site = sites[0]
    return text[:site.start()] + site[0].replace(old, new) + text[site.end():]


def require_proofs(proc):
    found = re.findall(r'^checked ws_(\w+) by term$', proc.stdout, re.M)
    if proc.returncode or proc.stderr or sorted(found) != sorted(THEOREMS):
        raise RuntimeError(f'Incomplete Form proof inventory: {found}\n{proc.stderr}')


def require_refutation(proc, module, theorem):
    diagnostic = rf'{module}\.form:[1-9]\d*: declaration {theorem} failed type checking\n?'
    if proc.returncode != 1 or proc.stdout or not re.fullmatch(diagnostic, proc.stderr):
        raise RuntimeError(f'Expected rejection at {theorem}, got {proc.returncode}: '
                           f'{proc.stdout[-200:]}{proc.stderr}')


def verify(directory, artifacts, write_bindings=False):
    binary = toolchain.stage(directory)
    files = {name: (HERE / f'{name}.form').read_bytes() for name in MODULES}
    declared = [n for body in files.values()
                for n in re.findall(r'^theorem ws_(\w+)\b', body.decode(), re.M)]
    if sorted(declared) != sorted(THEOREMS):
        raise RuntimeError(f'Unexpected Form theorem declarations: {declared}')
    for name, data in files.items():
        (directory / f'{name}.form').write_bytes(data)

    def check(name):
        proc = subprocess.run([binary, '--check', 'Access.form'], cwd=directory,
                              capture_output=True, text=True, timeout=60)
        if artifacts:
            (artifacts / f'{name}.log').write_text(proc.stdout + proc.stderr)
        return proc

    require_proofs(check('access'))
    print(f'PASS: {len(THEOREMS)} native Form theorems', flush=True)
    for name, (module, symbol, old, new, theorem) in FAULTS.items():
        path = directory / f'{module}.form'
        try:
            path.write_text(mutate(files[module].decode(), symbol, old, new))
            require_refutation(check(name), module, theorem)
        finally:
            path.write_bytes(files[module])
        print(f'PASS: rejected {name} at {theorem}', flush=True)

    bindings, rows = bridge.export(binary, artifacts, write_bindings)
    if artifacts:
        summary = {
            'bindings': bindings,
            'certified_rows': rows,
            'form_revision': toolchain.REVISION,
            'form_sha256': toolchain.BINARY_SHA256,
            'sources': {n: sha256(data).hexdigest() for n, data in files.items()},
            'proofs': ['ws_' + name for name in THEOREMS],
            'refutations': {name: fault[-1] for name, fault in FAULTS.items()},
        }
        (artifacts / 'summary.json').write_text(json.dumps(summary, indent=2) + '\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifacts', type=Path, help='New directory for proof logs and hashes')
    parser.add_argument('--write-bindings', action='store_true',
                        help='Regenerate verification-only adapters instead of checking for drift')
    args = parser.parse_args()
    if args.artifacts:
        args.artifacts.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR')) as tmp:
        verify(Path(tmp).resolve(), args.artifacts, args.write_bindings)
