# Purpose: reproduce the planning baseline's declared language inventory without executing project code.
# Outbound module/file tree:
# collect-code-inventory.py
# ├── Python standard library: argparse, collections, datetime, json, pathlib, subprocess
# └── Git read-only ls-files/rev-parse commands
# Inbound consuming file tree:
# collect-code-inventory.py
# ├── research/code-file-inventory.json, planning evidence
# └── 00-code-modularity-and-engineering-standards.md, reproduction instructions
"""Emit a bounded lexical inventory. Flags are candidates for review, not ownership decisions."""
import argparse
import collections
import datetime
import json
import pathlib
import subprocess

CODE_EXTENSIONS = {'.rs', '.py', '.sh', '.ps1', '.sql', '.ts', '.js', '.html', '.css', '.swift'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=pathlib.Path)
    args = parser.parse_args()
    root = pathlib.Path(__file__).resolve().parents[5]
    baseline = subprocess.check_output(['git', '-C', str(root), 'rev-parse', 'HEAD'], text=True).strip()
    tracked = subprocess.check_output(['git', '-C', str(root), 'ls-files', '-z']).decode().split('\0')
    rows = []
    for relative in tracked:
        if not relative or pathlib.PurePosixPath(relative).suffix.lower() not in CODE_EXTENSIONS:
            continue
        target = root / relative
        if not target.is_file():
            continue
        raw = target.read_bytes()
        if b'\0' in raw:
            continue
        text = raw.decode('utf-8', errors='replace')
        lines = text.splitlines()
        parts = pathlib.PurePosixPath(relative).parts
        first = next((line.strip() for line in lines if line.strip()), '')
        rows.append({
            'path': relative,
            'physical_lines': len(lines),
            'extension': target.suffix.lower(),
            'group': parts[1] if parts[0] == 'crates' and len(parts) > 1 else parts[0],
            'vendor_path': any(part in {'vendor', 'vendored', 'third-party', 'node_modules'} for part in parts),
            'test_path': any(part in {'tests', 'fixtures'} or part.endswith(('_tests', '_test')) for part in parts) or target.stem.startswith(('test_', 'tests_')) or target.stem.endswith(('_tests', '_test', '.test')),
            'generated_path_or_header': any(part in {'generated', 'gen'} for part in parts) or any(marker in '\n'.join(lines[:50]).lower() for marker in ('auto-generated', 'automatically generated')),
            'first_nonblank': first,
        })
    result = {
        'baseline': baseline,
        'captured': datetime.date.today().isoformat(),
        'method': 'Read-only tracked-file lexical scan. Physical lines use Python str.splitlines. Explicit language extension list; binary NUL candidates skipped. Test flags use tests/fixtures and *_tests/*_test path components, test_/tests_ filename prefixes and _tests/_test/.test suffixes. Generated flags use generated/gen path components or auto-generated/automatically generated text in the first 50 lines. These lexical candidates include false positives and require semantic classification.',
        'total_code_files': len(rows),
        'oversized_count': sum(row['physical_lines'] > 500 for row in rows),
        'extensions': dict(sorted(collections.Counter(row['extension'] for row in rows).items())),
        'oversized_by_group': dict(sorted(collections.Counter(row['group'] for row in rows if row['physical_lines'] > 500).items())),
        'files': rows,
    }
    content = json.dumps(result, indent=2) + '\n'
    if args.output:
        args.output.write_text(content)
    else:
        print(content, end='')


if __name__ == '__main__':
    main()
