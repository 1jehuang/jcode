# Purpose: Inventory every index-tracked path against current worktree bytes.
# Invariants: Discovery never follows symlinks or silently drops missing files.
# Outbound module/file tree:
# scripts/architecture/inventory.py
# ├── external: hashlib [runtime]
# ├── external: pathlib [runtime]
# ├── external: subprocess [runtime]
# └── scripts/architecture/physical_lines.py
# Inbound consuming file tree:
# scripts/architecture/inventory.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
from __future__ import annotations
import hashlib
from pathlib import Path
import subprocess

from .physical_lines import DATA_SUFFIXES, language, physical_lines


def tracked_paths(root: Path) -> list[str]:
    result = subprocess.run(['git', 'ls-files', '-z', '--cached'], cwd=root,
                            check=True, stdout=subprocess.PIPE)
    return sorted(set(result.stdout.decode('utf-8', 'surrogateescape').split('\0')) - {''})


def inventory(root: Path, paths: list[str] | None = None) -> list[dict]:
    records = []
    for name in sorted(set(tracked_paths(root) if paths is None else paths)):
        path = root / name
        record = {'path': name, 'repository': 'current', 'classification': 'unknown',
                  'language': None, 'physical_lines': None, 'sha256': None}
        # Reject directory symlinks too, so inventory cannot read outside its root.
        if (Path(name).is_absolute() or '..' in Path(name).parts or '\\' in name):
            record['error'] = 'unsafe repository path'
        elif any(parent.is_symlink() for parent in [path, *path.parents]
               if parent != root and root in parent.parents):
            record['error'] = 'symlink requires explicit artifact policy'
        elif not path.is_file():
            record['error'] = 'tracked path missing or not a regular file'
        else:
            data = path.read_bytes()
            lang = language(name, data)
            record.update(language=lang, physical_lines=physical_lines(data),
                          sha256=hashlib.sha256(data).hexdigest())
            if lang:
                record['classification'] = 'code'
            elif path.suffix.lower() in DATA_SUFFIXES or path.name in {
                'LICENSE', 'COPYING', 'NOTICE', '.gitignore', '.gitattributes', '.gitkeep',
            }:
                record['classification'] = 'artifact'
            if lang:
                parts = Path(name).parts
                record['source_role_candidate'] = (
                    'vendor' if 'vendor' in parts else
                    'fixture' if 'fixtures' in parts else
                    'test' if any(p == 'tests' or p.startswith('test_') or p.endswith('_tests.rs') for p in parts) else
                    'build' if path.name == 'build.rs' else
                    'schema' if lang == 'protobuf' else
                    'embedded-template' if lang == 'embedded-source' else 'source')
            else:
                record['artifact_role'] = ('documentation' if path.suffix == '.md' else
                                           'metadata' if path.suffix in {'.json', '.toml', '.yml', '.yaml'} else
                                           'asset-or-data')
            record['lexical_flags'] = sorted(flag for flag, present in {
                'vendor': 'vendor' in path.parts,
                'test': any(p in {'tests', 'fixtures'} or p.startswith('test_')
                            or p.endswith('_tests.rs') for p in Path(name).parts),
                'generated': b'@generated' in data[:4096] or b'DO NOT EDIT' in data[:4096],
                'build': path.name == 'build.rs',
            }.items() if present)
        records.append(record)
    return records
