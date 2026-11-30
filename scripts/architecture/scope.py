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


def changed_paths(root, base, tracked):
    try:
        return _changed_paths(root, base, tracked)
    except subprocess.CalledProcessError as exc:
        raise ValueError('cannot resolve or diff changed-from commit') from exc


def _changed_paths(root, base, tracked):
    resolved = subprocess.run(['git', 'rev-parse', '--verify', base + '^{commit}'],
                              cwd=root, check=True, stdout=subprocess.PIPE).stdout.decode().strip()
    result = subprocess.run(['git', 'diff', '--name-only', '-z', '--diff-filter=ACMRTUXB',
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
