# Purpose: Select changed tracked files while retaining global architecture failures.
# Invariants: Git revisions resolve before diffing; scopes never erase release evidence.
# Outbound module/file tree:
# scripts/architecture/scope.py
# └── external: subprocess [runtime]
# Inbound consuming file tree:
# scripts/architecture/scope.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
import subprocess

# Ratchet: added files must meet these two rules; ledger rows are regenerated only by root.
NEW_FILE_RULES = ('missing first-comment Purpose header', '>500 physical lines without reviewed extraction decision')
LEDGER_ROWS = ('inventory ledger row', 'stale row for removed path')


def changed_paths(root, base, tracked, diff_filter='ACMRTUXB'):
    try:
        return _changed_paths(root, base, tracked, diff_filter)
    except subprocess.CalledProcessError as exc:
        raise ValueError('cannot resolve or diff changed-from commit') from exc


def _changed_paths(root, base, tracked, diff_filter):
    resolved = subprocess.run(['git', 'rev-parse', '--verify', base + '^{commit}'],
                              cwd=root, check=True, stdout=subprocess.PIPE).stdout.decode().strip()
    # Explicit rename detection keeps a moved legacy file out of the added set.
    result = subprocess.run(['git', 'diff', '--name-only', '-z', '--find-renames', '--diff-filter=' + diff_filter,
                             resolved, '--'], cwd=root, check=True, stdout=subprocess.PIPE)
    changed = set(result.stdout.decode('utf-8', 'surrogateescape').split('\0')) - {''}
    return sorted(changed & set(tracked)), resolved


def apply(report, selected, global_errors):
    selected = set(selected)
    known = {r['path'] for r in report['files']}
    release = list(report['errors'])
    errors = set(global_errors)
    errors.update(e for e in release if e.split(': ', 1)[0] in selected)
    errors.update(p + ': requested path is not tracked' for p in selected - known)
    # Reject cycles touching scope even when a legacy report-only policy is used.
    for component in report['graph']['cycles']:
        if selected.intersection(component):
            errors.add('dependency cycle: ' + ', '.join(component))
    report['release_errors'] = release
    report['errors'] = sorted(errors)
    report['summary']['scope_errors'] = len(errors)
    report['scope'] = sorted(selected)
    return report


def ratchet(report, added, governed):
    """Fail only new debt: governed paths keep every rule, added paths the header and size rules."""
    global_errors, selected = set(report['global_errors']), set(report['scope'])

    def kept(error):
        if any(row in error for row in LEDGER_ROWS):
            return False
        path = error.split(': ', 1)[0]
        if error in global_errors or path in governed or path not in selected:
            return True
        # Modified ungoverned legacy paths carry no header or record debt.
        return path in added and any(rule in error for rule in NEW_FILE_RULES)
    report['errors'] = [e for e in report['errors'] if kept(e)]
    report['summary']['scope_errors'] = len(report['errors'])
    report['ratchet'] = {'added': sorted(selected.intersection(added)),
                         'governed': sorted(selected.intersection(governed))}
    return report
