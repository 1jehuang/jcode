# Purpose: Extract Python import evidence and Rust lexical dependency candidates.
# Invariants: Candidates never claim call-graph completeness or execute source.
# Outbound module/file tree:
# scripts/architecture/edges.py
# ├── external: ast [runtime]
# └── external: re [runtime]
# Inbound consuming file tree:
# scripts/architecture/edges.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
import ast
import re


def candidates(text: str, language: str) -> list[dict]:
    if language == 'python':
        tree = ast.parse(text)
        result = []
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                result.extend({'module': a.name, 'line': node.lineno, 'kind': 'static',
                               'confidence': 'syntax'} for a in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module != '__future__':
                names = [node.module] if node.module else [a.name for a in node.names]
                result.extend({'module': '.' * node.level + (name or ''),
                               'line': node.lineno, 'kind': 'static',
                               'confidence': 'syntax'} for name in names)
        return sorted(result, key=lambda item: (item['line'], item['module']))
    if language == 'rust':
        result = []
        for number, line in enumerate(text.splitlines(), 1):
            match = re.search(r'\b(mod|use|include!|include_str!|include_bytes!)\s*([\w:]+|\([^)]*\))', line)
            if match:
                result.append({'module': match[2], 'line': number,
                               'kind': 'include' if match[1].startswith('include') else 'static',
                               'confidence': 'lexical-candidate'})
        return result
    return []


def uncovered_python(candidates_: list[dict], outbound: list[dict]) -> list[str]:
    """Require each Python import to have a declared edge with import evidence.

    Evidence uses `import:<module>` including relative dots. This checks
    declaration freshness without guessing package resolution or aliases.
    """
    evidence = {token for edge in outbound for token in edge['evidence'].split()}
    return sorted({c['module'] for c in candidates_
                   if 'import:' + c['module'] not in evidence})
