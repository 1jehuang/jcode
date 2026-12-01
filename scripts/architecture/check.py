# Purpose: Run tracked inventory, cohort, ownership, header, extraction and ledger gates as one CLI.
# Invariants: Unknown records fail; output ordering and source hashes are stable.
# Outbound module/file tree:
# scripts/architecture/check.py
# ├── external: argparse [runtime]
# ├── external: json [runtime]
# ├── external: pathlib [runtime]
# ├── external: sys [runtime]
# ├── scripts/architecture/cohorts.py
# ├── scripts/architecture/edges.py
# ├── scripts/architecture/extraction_ledger.py
# ├── scripts/architecture/graph.py
# ├── scripts/architecture/headers.py
# ├── scripts/architecture/inventory.py
# ├── scripts/architecture/ledger.py
# ├── scripts/architecture/manifest.py
# ├── scripts/architecture/rust_edges.py
# └── scripts/architecture/scope.py
# Inbound consuming file tree:
# scripts/architecture/check.py
# ├── .github/workflows/architecture.yml
# └── scripts/test_architecture.py
import argparse
import json
from pathlib import Path
import sys

from . import cohorts, edges, extraction_ledger, graph, headers, inventory, ledger, manifest, rust_edges, scope


def check(root: Path, ownership: dict, decisions: dict, paths=None, boundaries=None, cohort_rules=None) -> dict:
    records = inventory.inventory(root, paths)
    assigned = cohorts.assign(root, records, cohort_rules) if cohort_rules else {}
    known = {record['path'] for record in records}
    errors = manifest.validate(ownership, known)
    schema_errors = list(errors)
    files = ownership.get('files', {})
    if not isinstance(files, dict):
        files = {}
    for record in records:
        path = record['path']
        override = files.get(path)
        if isinstance(override, dict) and 'classification' in override:
            if (override.get('classification') != 'code' or override.get('language') != 'yaml'
                    or not path.startswith('.github/workflows/') or not path.endswith(('.yml', '.yaml'))
                    or override.get('kind') != 'first-party'):
                errors.append(f'{path}: invalid explicit workflow classification')
                schema_errors.append(f'{path}: invalid explicit workflow classification')
            elif 'error' not in record:
                record.update(classification='code', language='yaml', classification_evidence='reviewed ownership workflow override')
        if 'error' in record:
            errors.append(f"{path}: {record['error']}")
        if record['classification'] == 'unknown':
            errors.append(f'{path}: unknown classification')
        node = files.get(path)
        entry = assigned.get(path)
        if entry is not None:
            record['inventory'] = {k: v for k, v in entry.items() if k != 'errors'}
            errors.extend(entry['errors'])
            if entry['cohort'] is None and (isinstance(node, dict) or record['classification'] != 'code'):
                errors.append(f'{path}: unknown ownership, no inventory cohort rule')
            if (isinstance(node, dict) and node.get('kind') in {'vendor', 'generated'}
                    and entry['classification'] != node['kind']):
                errors.append(f"{path}: ownership kind {node['kind']} needs matching reviewed cohort classification")
        if record['classification'] != 'code':
            continue
        if not isinstance(node, dict):
            errors.append(f'{path}: unknown source ownership' if not (entry and entry['cohort']) else
                          f"{path}: per-file ownership record pending in cohort {entry['cohort']} (M2 remediation debt)")
            # Unknown large files remain explicit assessment failures too.
            record['ownership_kind'] = 'first-party'
            if 'error' not in record:
                try:
                    leading = headers.first_comment((root / path).read_text(encoding='utf-8'), record['language'])
                    record['header_status'] = ('unverified-metadata' if any(
                        line.startswith('Purpose:') for line in leading) else 'missing')
                    if record['header_status'] == 'missing':
                        errors.append(f'{path}: missing first-comment Purpose header')
                except UnicodeError:
                    errors.append(f'{path}: code is not UTF-8')
        else:
            if node.get('kind') == 'artifact':
                errors.append(f'{path}: code cannot use artifact ownership')
            record.update(owner=node.get('owner'), ownership_kind=node.get('kind'),
                          role=node.get('role'), build_identity=node.get('build_identity'),
                          outbound=node.get('outbound'), inbound=manifest.inbound(files, path))
            node_valid = not manifest.validate({'files': {path: node}}, known)
            if node_valid and node['kind'] in {'first-party', 'generated'} and 'error' not in record:
                try:
                    text = (root / path).read_text(encoding='utf-8')
                    issues = headers.verify(text, record['language'], path, node, record['inbound'])
                    record['dependency_candidates'] = edges.candidates(text, record['language'])
                    if record['language'] == 'python':
                        issues += [f'{path}: undeclared Python import {name}' for name in
                                   edges.uncovered_python(record['dependency_candidates'], node['outbound'])]
                    if record['language'] == 'rust':
                        issues += rust_edges.verify(text, path, known, node['outbound'])
                    record['dependency_completeness'] = ('python-imports' if record['language'] == 'python'
                                                         else 'unresolved-static-and-dynamic')
                except SyntaxError as exc:
                    issues = [f'{path}: invalid Python syntax at line {exc.lineno}']
                except UnicodeError:
                    issues = [f'{path}: code is not UTF-8']
                record['header_status'] = 'failed' if issues else 'verified'
                errors.extend(issues)
    graph_result = graph.analyze(files, boundaries or {}) if not manifest.validate(ownership, known) else {
        'cycles': [], 'errors': ['ownership: graph blocked by invalid manifest']}
    errors.extend(graph_result['errors'])
    errors.extend(extraction_ledger.validate(records, decisions))
    return {'version': 1, 'measurement': 'index paths with current worktree bytes',
            'line_algorithm': 'LF count plus final unterminated line',
            'summary': {'tracked': len(records),
                        'code': sum(r['classification'] == 'code' for r in records),
                        'oversized_code': sum(r['classification'] == 'code' and
                                              (r['physical_lines'] or 0) > 500 for r in records),
                        'errors': len(set(errors))},
            'global_errors': sorted(set(schema_errors + graph_result['errors'] + [
                e for e in errors if e.endswith('unknown classification')])),
            'graph': graph_result,
            'files': records, 'errors': sorted(set(errors))}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--ownership', type=Path, default=Path('architecture/module-ownership.json'))
    parser.add_argument('--ledger', type=Path, default=Path('architecture/extraction-decisions.json'))
    parser.add_argument('--boundaries', type=Path, default=Path('architecture/dependency-boundaries.json'))
    parser.add_argument('--cohorts', type=Path, default=Path('architecture/inventory-cohorts.json'))
    parser.add_argument('--inventory-ledger', type=Path, default=Path('architecture/inventory-ledger.json'))
    parser.add_argument('--write-ledger', action='store_true', help='regenerate the inventory ledger first')
    parser.add_argument('--output', type=Path, help='JSON report, otherwise stdout')
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument('--only', action='append', default=[], help='check these tracked paths, repeatable')
    selection.add_argument('--changed-from', help='check tracked changes relative to this commit')
    parser.add_argument('--ratchet', action='store_true',
                        help='with --changed-from, fail only new debt (see architecture/README.md)')
    args = parser.parse_args(argv)
    if args.ratchet and args.changed_from is None:
        parser.error('--ratchet requires --changed-from')
    try:
        root = args.root.resolve()
        owners = manifest.load(root / args.ownership)
        report = check(root, owners, manifest.load(root / args.ledger),
                       boundaries=manifest.load(root / args.boundaries),
                       cohort_rules=cohorts.load(root / args.cohorts))
        table = ledger.rows(report)
        if args.write_ledger:
            payload, table = ledger.dump(table, args.inventory_ledger.as_posix())
            (root / args.inventory_ledger).write_text(payload, encoding='utf-8')
        report = ledger.apply(report, table, ledger.load(root / args.inventory_ledger))
        if args.changed_from is not None:
            selected, resolved = scope.changed_paths(root, args.changed_from,
                                                     [r['path'] for r in report['files']])
            report = scope.apply(report, selected, report['global_errors'])
            report['changed_from'] = resolved
            if args.ratchet:
                added = scope.changed_paths(root, resolved, selected, 'A')[0]
                files = owners.get('files')
                report = scope.ratchet(report, added, set(files) if isinstance(files, dict) else set())
        elif args.only:
            report = scope.apply(report, args.only, report['global_errors'])
        payload = json.dumps(report, indent=2, sort_keys=True) + '\n'
        if args.output:
            args.output.write_text(payload, encoding='utf-8')
        else:
            print(payload, end='')
        return int(bool(report['errors']))
    except (OSError, ValueError, TypeError) as exc:
        print(f'architecture: {exc}', file=sys.stderr)
        return 2


if __name__ == '__main__':
    raise SystemExit(main())
