# Purpose: Render reviewed dependency headers for explicitly selected source files.
# Invariants: Only existing leading comments are replaced; metadata supplies all prose.
# Outbound module/file tree:
# scripts/architecture/render_headers.py
# ├── external: argparse [runtime]
# ├── external: pathlib [runtime]
# ├── scripts/architecture/headers.py
# └── scripts/architecture/manifest.py
# Inbound consuming file tree:
# scripts/architecture/render_headers.py
# └── scripts/test_architecture.py
import argparse
from pathlib import Path

from . import headers, manifest


def render(text, path, node, consumers):
    """Rust/Python renderer refuses block licenses rather than overwriting them."""
    lines = text.splitlines(keepends=True)
    end = 0
    prefix = '//! ' if path.endswith('.rs') else '# '
    while end < len(lines) and (lines[end].startswith('//!') or
                               (not path.endswith('.rs') and lines[end].startswith('# '))):
        if any(word in lines[end].lower() for word in ('copyright', 'license', 'spdx')):
            raise ValueError(path + ': preserve legal notices with manual header placement')
        end += 1
    if lines and (lines[0].startswith(('/*', '<!--')) or
                  (lines[0].startswith('#!') and not
                   (path.endswith('.rs') and lines[0].startswith('#![')))):
        raise ValueError(path + ': unsupported leading material, place header manually')
    result = '\n'.join(prefix + line for line in headers.expected(path, node, consumers)) + '\n'
    return result + ''.join(lines[end:])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--ownership', type=Path, default=Path('architecture/module-ownership.json'))
    parser.add_argument('--write', action='store_true')
    parser.add_argument('paths', nargs='+')
    args = parser.parse_args(argv)
    root = args.root.resolve()
    files = manifest.load(root / args.ownership)['files']
    for path in args.paths:
        if not manifest.valid_path(path) or path not in files:
            raise ValueError('unregistered or unsafe path: ' + path)
        target = root / path
        if target.is_symlink() or any(p.is_symlink() for p in target.parents if root in p.parents):
            raise ValueError('symlink source path: ' + path)
        output = render(target.read_text(), path, files[path], manifest.inbound(files, path))
        if args.write:
            target.write_text(output)
        else:
            print(output, end='')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
