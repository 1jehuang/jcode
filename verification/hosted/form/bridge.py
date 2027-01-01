"""Export Form's small Bit decisions to verification-only backend predicates."""

from hashlib import sha256
from itertools import product
from pathlib import Path
import re
import subprocess


ROOT = Path(__file__).resolve().parents[2]  # verification/
RUST = ('Account', 'Turn', 'Active', 'Renew', 'Selection', 'Device', 'Guest', 'Source', 'Git')
MODELS = ('Bound', 'Git')


def signatures(source):
    # Read only the interface. Never parse, translate or evaluate Form bodies here.
    headers = re.findall(r'^def ws([A-Z][a-z]+) \(([a-zA-Z ]+) : Bit\) : Bit :=', source, re.M)
    names = [name for name, _ in headers]
    if sorted(names) != sorted(set(RUST + MODELS)):
        raise RuntimeError(f'Unexpected Form gate interface: {names}')
    gates = {}
    for name, fields in headers:
        args = re.sub(r'[A-Z]', lambda m: '_' + m[0].lower(), fields).split()
        if len(args) != (2 if name == 'Source' else 3) or len(set(args)) != len(args):
            raise RuntimeError(f'Invalid gate arguments: {name} {args}')
        gates[name] = args
    return gates


def decisions(binary, calls):
    # The evaluator is NOT the proof checker. Replay every returned bit below.
    expr = 'nil'
    for call in reversed(calls):
        expr = f'(cons (pick Nat ({call}) one zero) {expr})'
    job = binary.parent / 'Evaluate.form'
    job.write_text(f'import Gates\n\ndef answers : NList := {expr}\n')
    output = subprocess.check_output([binary, '--eval', job.name, 'answers'],
                                     cwd=binary.parent, text=True, timeout=60)
    return decode(output, len(calls))


def decode(output, count):
    bits = re.findall(r'\(cons (zero|\(succ zero\)) ', output)
    if len(bits) != count or output != ''.join(f'(cons {b} ' for b in bits) + 'nil' + ')' * count + '\n':
        raise RuntimeError('Invalid Form gate table')
    return [b != 'zero' for b in bits]


def certify(binary, calls, answers, artifacts):
    goals = ['import Gates', '']
    for i, (call, result) in enumerate(zip(calls, answers, strict=True)):
        test = f'({call})' if result else f'(notB ({call}))'
        goals.append(f'theorem row_{i} : Holds {test} by decide')
    job = binary.parent / 'Certificate.form'
    job.write_text('\n'.join(goals) + '\n')
    proc = subprocess.run([binary, '--check', job.name], cwd=binary.parent,
                          text=True, capture_output=True, timeout=60)
    if artifacts:
        (artifacts / job.name).write_bytes(job.read_bytes())
        (artifacts / 'certificate.log').write_text(proc.stdout + proc.stderr)
    checked = re.findall(r'^checked row_(\d+) by term$', proc.stdout, re.M)
    if proc.returncode or proc.stderr or checked != [str(i) for i in range(len(calls))]:
        raise RuntimeError(f'Form did not certify the gate table: {proc.stderr}')


def render(gates, table):
    # One accepting tuple per current guard. Require an explicit review before
    # introducing disjunction, rather than silently dropping qualifying rows.
    header = 'Generated from verification/hosted/form/Gates.form. Do not edit.'
    rust = ['// ' + header]
    smt = ['# ' + header, 'import z3 as z']
    tla = ['-------------------------- MODULE WorkspaceGates --------------------------', '\\* ' + header]
    for name, args in gates.items():
        allowed = [inputs for inputs, ok in table[name] if ok]
        if len(allowed) != 1:
            raise RuntimeError(f'Expected one accepting row for {name}')
        terms = list(zip(args, allowed[0], strict=True))
        params = ', '.join(args)
        if name in RUST:
            typed = ', '.join(f'{arg}: bool' for arg in args)
            body = ' && '.join(arg if yes else '!' + arg for arg, yes in terms)
            rust += ['', f'pub fn {name.lower()}({typed}) -> bool {{', f'    {body}', '}']
        if name in MODELS:
            body = ', '.join(arg if yes else f'z.Not({arg})' for arg, yes in terms)
            smt += ['', '', f'def {name.lower()}({params}):', f'    return z.And({body})']
            body = ' /\\ '.join(arg if yes else '~' + arg for arg, yes in terms)
            tla += ['', f'Ws{name}({params}) == {body}']
    tla.append('=' * 76)
    return {'kani/form_gates.rs': rust, 'hosted/form_gates.py': smt, 'tla/WorkspaceGates.tla': tla}


def export(binary, artifacts, write=False):
    gates = signatures((binary.parent / 'Gates.form').read_text())
    rows = [(name, bits) for name, args in gates.items()
            for bits in product((False, True), repeat=len(args))]
    calls = ['ws' + name + ' ' + ' '.join('yes' if b else 'no' for b in bits) for name, bits in rows]
    answers = decisions(binary, calls)
    certify(binary, calls, answers, artifacts)
    table = {name: [] for name in gates}
    for (name, bits), result in zip(rows, answers, strict=True):
        table[name].append((bits, result))
    outputs = render(gates, table)
    hashes = {}
    for path, lines in outputs.items():
        data = ('\n'.join(lines) + '\n').encode()
        hashes[path] = sha256(data).hexdigest()
        if write:
            (ROOT / path).write_bytes(data)
        elif (ROOT / path).read_bytes() != data:
            raise RuntimeError(f'{path} is stale. Review Gates.form and run verify.py --write-bindings')
    print(f'PASS: {len(calls)} Form decisions certified for Kani, Z3 and TLC', flush=True)
    return hashes, len(calls)
