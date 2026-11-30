# Purpose: Reject unreviewed or stale large-file extraction decisions.
# Invariants: Every decision binds exact bytes, reviewer and bounded disposition.
# Outbound module/file tree:
# scripts/architecture/extraction_ledger.py
# └── external: datetime [runtime]
# Inbound consuming file tree:
# scripts/architecture/extraction_ledger.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
from __future__ import annotations
from datetime import date

REQUIRED = ('owner', 'reviewer', 'responsibilities', 'caller_effect_paths',
            'state_authority', 'interfaces', 'destinations', 'checks',
            'migration', 'rollback', 'alternatives')


def validate(records: list[dict], ledger: dict, today: date | None = None) -> list[str]:
    today = today or date.today()
    errors = []
    decisions = ledger.get('files')
    if not isinstance(decisions, dict):
        return ['extraction ledger: files must be an object']
    by_path = {r['path']: r for r in records}
    for path in sorted(decisions):
        if path not in by_path:
            errors.append(f'{path}: stale extraction path')
    for record in records:
        if record.get('ownership_kind') not in {'first-party', 'generated'}:
            continue
        if (record.get('physical_lines') or 0) <= 500:
            continue
        path = record['path']
        decision = decisions.get(path)
        if not isinstance(decision, dict):
            errors.append(f'{path}: >500 physical lines without reviewed extraction decision')
            continue
        for field in REQUIRED:
            if not isinstance(decision.get(field), str) or not decision[field].strip():
                errors.append(f'{path}: extraction missing {field}')
        if decision.get('owner') != record.get('owner'):
            errors.append(f'{path}: extraction owner differs from source owner')
        if decision.get('sha256') != record['sha256']:
            errors.append(f'{path}: extraction decision invalidated by source change')
        if decision.get('disposition') != 'bounded-exception':
            errors.append(f'{path}: extraction remains unfinished')
        for field in ('reason', 'rereview_trigger'):
            if not isinstance(decision.get(field), str) or not decision[field].strip():
                errors.append(f'{path}: exception missing {field}')
        maximum = decision.get('max_lines')
        if type(maximum) is not int or maximum < record['physical_lines']:
            errors.append(f'{path}: exception line bound exceeded or missing')
        try:
            expiry = date.fromisoformat(decision.get('expires', ''))
            if expiry <= today:
                errors.append(f'{path}: extraction exception expired')
        except (TypeError, ValueError):
            errors.append(f'{path}: invalid exception expiry')
    return errors
