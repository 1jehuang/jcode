# Purpose: Verify first-comment purpose and exact direct dependency trees.
# Invariants: Header text is reviewed metadata, never inferred from filenames.
# Outbound module/file tree:
# scripts/architecture/headers.py
# └── external: re [runtime]
# Inbound consuming file tree:
# scripts/architecture/headers.py
# ├── scripts/architecture/check.py
# ├── scripts/architecture/render_headers.py
# └── scripts/test_architecture.py
import re


def first_comment(text: str, language: str) -> list[str]:
    """Read only leading comments after optional shebang/encoding and license.

    Block comments are accepted for C-family, CSS and HTML. A license may
    precede Purpose inside the same leading comment sequence. Code cannot.
    """
    lines = text.splitlines()
    result = []
    block = None
    markers = {'rust': ('//!', '///', '//'), 'javascript': ('//',),
               'typescript': ('//',), 'swift': ('//',), 'c': ('//',),
               'cpp': ('//',), 'go': ('//',), 'sql': ('--',),
               'html': (), 'css': ()}.get(language, ('#',))
    for index, raw in enumerate(lines):
        line = raw.strip()
        if index == 0 and line.startswith('#!'):
            continue
        if index < 2 and re.match(r'#.*coding[:=]\s*[-\w.]+', line):
            continue
        if not line:
            if result:
                result.append('')
            continue
        if block:
            ending = line.find(block)
            result.append(line[:ending].strip().lstrip('*').strip() if ending >= 0
                          else line.lstrip('*').strip())
            if ending >= 0:
                if line[ending + len(block):].strip():
                    break
                block = None
            continue
        opener = next(((start, end) for start, end in [('/*', '*/'), ('<!--', '-->')]
                       if line.startswith(start)), None)
        if opener:
            start, end = opener
            body = line[len(start):]
            if end in body:
                content, tail = body.split(end, 1)
                result.append(content.strip())
                if tail.strip():
                    break
            else:
                result.append(body.strip())
                block = end
            continue
        marker = next((mark for mark in markers if line.startswith(mark)), None)
        if marker is None:
            break
        result.append(line[len(marker):].strip())
    return result


def tree(title: str, path: str, children: list[str]) -> list[str]:
    children = sorted(children)
    return [title, path] + ([f'{"└──" if i == len(children)-1 else "├──"} {child}'
                            for i, child in enumerate(children)] if children else ['└── none'])


def expected(path: str, node: dict, consumers: list[str]) -> list[str]:
    result = ['Purpose: ' + node['purpose'], 'Invariants: ' + node['invariants']]
    targets = [edge['target'] + (f" [{edge['usage']}]" if edge['target'].startswith('external: ')
                               else '') for edge in node['outbound']]
    result += tree('Outbound module/file tree:', path, targets)
    if node['reusable']:
        result += tree('Inbound consuming file tree:', path, consumers)
    return result


def verify(text: str, language: str, path: str, node: dict, consumers: list[str]) -> list[str]:
    actual = [line for line in first_comment(text, language) if line]
    try:
        start = next(i for i, line in enumerate(actual) if line.startswith('Purpose:'))
    except StopIteration:
        return [f'{path}: missing first-comment Purpose header']
    wanted = expected(path, node, consumers)
    if actual[start:start + len(wanted)] != wanted:
        return [f'{path}: stale purpose/invariants or direct dependency tree']
    tail = actual[start + len(wanted):]
    if any(line.startswith(('├──', '└──', 'Inbound consuming', 'Outbound module')) for line in tail):
        return [f'{path}: unexpected extra tree entries']
    return []
