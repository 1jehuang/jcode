# Purpose: Project the checked inventory into the committed ledger and report its staleness and debts.
# Invariants: Ledger bytes are a pure function of tracked files and reviewed metadata; any drift fails.
# Outbound module/file tree:
# scripts/architecture/ledger.py
# ├── external: json [runtime]
# ├── external: pathlib [runtime]
# └── scripts/architecture/physical_lines.py
# Inbound consuming file tree:
# scripts/architecture/ledger.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
from __future__ import annotations
import json
from pathlib import Path

from .physical_lines import physical_lines

COLUMNS = ['path', 'classification', 'language', 'build_identity', 'cohort', 'phase', 'owner',
           'physical_lines', 'record_status', 'header_status']
HINT = 'regenerate with python3 -m scripts.architecture.check --write-ledger'
CATEGORIES = [('unknown_ownership', ('unknown source ownership', 'unknown ownership, no inventory cohort')),
              ('unknown_classification', ('unknown classification',)),
              ('record_debt', ('(M2 remediation debt)',)),
              ('header_debt', ('missing first-comment Purpose header',)),
              ('extraction_debt', ('>500 physical lines without reviewed extraction decision',)),
              ('ledger_stale', ('inventory ledger',))]


def rows(report: dict) -> list[list]:
    result = []
    for record in report['files']:
        entry = record.get('inventory') or {}
        reviewed = 'owner' in record
        result.append([record['path'], entry.get('classification'), entry.get('language'),
                       entry.get('build_identity'), entry.get('cohort'), entry.get('phase'),
                       record.get('owner') if reviewed else entry.get('cohort'), record['physical_lines'],
                       'reviewed' if reviewed else 'pending' if record['classification'] == 'code'
                       else 'not-required',
                       record.get('header_status') or ('not-applicable' if record['classification'] != 'code'
                                                       else 'not-checked')])
    return result


def dump(table: list[list], own_path: str) -> tuple[str, list[list]]:
    """Serialize one row per line; the ledger's own row records its final line count."""
    def text():
        body = ',\n'.join('    ' + json.dumps(row, ensure_ascii=False) for row in table)
        return ('{\n  "version": 1,\n  "columns": ' + json.dumps(COLUMNS) + ',\n  "files": [\n'
                + body + '\n  ]\n}\n')
    for row in table:
        if row[0] == own_path:
            # Row count fixes the line count, so one rewrite reaches the fixed point.
            row[7] = physical_lines(text().encode('utf-8'))
    return text(), table


def load(path: Path):
    if not path.is_file():
        return None
    value = json.loads(path.read_text(encoding='utf-8'))
    if not isinstance(value, dict) or value.get('version') != 1 or not isinstance(value.get('files'), list):
        raise ValueError(f'{path}: expected inventory ledger version 1')
    return value


def apply(report: dict, table: list[list], committed) -> dict:
    """Add stale-row findings; path-scoped rows stay in scope, removed rows are global."""
    errors, global_errors = set(report['errors']), set(report['global_errors'])
    if committed is None or committed.get('columns') != COLUMNS:
        global_errors.add(f'inventory ledger: missing or wrong columns, {HINT}')
    else:
        old = {row[0]: row for row in committed['files'] if isinstance(row, list) and row}
        current = {row[0] for row in table}
        for row in table:
            if row[0] not in old:
                errors.add(f'{row[0]}: missing inventory ledger row, {HINT}')
            elif old[row[0]] != row:
                errors.add(f'{row[0]}: stale inventory ledger row, {HINT}')
        global_errors.update(f'inventory ledger: stale row for removed path {path}, {HINT}'
                             for path in sorted(set(old) - current))
    errors |= global_errors
    report['errors'], report['global_errors'] = sorted(errors), sorted(global_errors)
    report['summary']['errors'] = len(errors)
    report['summary']['categories'] = categories(report['errors'])
    report['summary']['unknown_ownership_files'] = report['summary']['categories']['unknown_ownership']
    return report


def categories(errors: list[str]) -> dict:
    counts = {name: 0 for name, _ in CATEGORIES}
    counts['other'] = 0
    for error in errors:
        name = next((name for name, needles in CATEGORIES if any(n in error for n in needles)), 'other')
        counts[name] += 1
    return counts
