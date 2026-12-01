# Purpose: Resolve literal Rust module and include declarations to repository files.
# Invariants: Unresolved declarations remain findings; lexical candidates are not calls.
# Outbound module/file tree:
# scripts/architecture/rust_edges.py
# ├── external: pathlib [runtime]
# └── external: re [runtime]
# Inbound consuming file tree:
# scripts/architecture/rust_edges.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
from pathlib import PurePosixPath
import re


def normalize(path):
    parts = []
    for part in PurePosixPath(path).parts:
        if part == '..':
            if not parts:
                return None
            parts.pop()
        elif part != '.':
            parts.append(part)
    return '/'.join(parts)


def resolve(text, path, known):
    parent = PurePosixPath(path).parent
    module_dir = parent if PurePosixPath(path).name in {'lib.rs', 'main.rs', 'mod.rs'} else parent / PurePosixPath(path).stem
    result, unresolved = [], []
    # Comment lines cannot declare modules. Multiline/block syntax stays uncertain.
    cleaned = '\n'.join(line.split('//', 1)[0] for line in text.splitlines())
    declarations = re.finditer(r'(?:#\[path\s*=\s*"([^"\n]+)"\]\s*)?(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;', cleaned)
    for match in declarations:
        override, name = match.groups()
        options = [str(parent / override)] if override else [str(module_dir / (name + '.rs')), str(module_dir / name / 'mod.rs')]
        found = [normalize(candidate) for candidate in options if normalize(candidate) in known]
        if len(found) != 1:
            unresolved.append('mod ' + name)
        else:
            result.append(found[0])
    for match in re.finditer(r'include(?:_str|_bytes)?!\s*\(\s*"([^"\n]+)"\s*\)', cleaned):
        candidate = normalize(parent / match[1])
        if candidate in known:
            result.append(candidate)
        else:
            unresolved.append('include ' + match[1])
    return sorted(set(result)), sorted(set(unresolved))


def verify(text, path, known, outbound):
    targets, unresolved = resolve(text, path, known)
    declared = {edge['target'] for edge in outbound}
    return ([f'{path}: undeclared Rust file dependency {target}' for target in targets if target not in declared]
            + [f'{path}: unresolved Rust declaration {item}' for item in unresolved])
