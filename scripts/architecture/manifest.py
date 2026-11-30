# Purpose: Validate reviewed ownership and dependency records without inferred owners.
# Invariants: Paths are repository-relative; every edge carries evidence and usage.
# Outbound module/file tree:
# scripts/architecture/manifest.py
# ├── external: json [runtime]
# └── external: pathlib [runtime]
# Inbound consuming file tree:
# scripts/architecture/manifest.py
# ├── scripts/architecture/check.py
# ├── scripts/architecture/render_headers.py
# └── scripts/test_architecture.py
import json
from pathlib import Path, PurePosixPath

KINDS = {'first-party', 'vendor', 'generated', 'artifact'}
EDGE_KINDS = {'declaration', 'static', 'dynamic', 'include', 'macro', 'conditional', 'host-service'}


def valid_path(value):
    return (isinstance(value, str) and bool(value) and '\\' not in value
            and not PurePosixPath(value).is_absolute()
            and '..' not in value.split('/') and '.' not in value.split('/')
            and '' not in value.split('/'))


def load(path: Path) -> dict:
    value = json.loads(path.read_text(encoding='utf-8'))
    if not isinstance(value, dict) or value.get('version') != 1:
        raise ValueError(f'{path}: expected object with version 1')
    includes = value.get('includes', [])
    if not isinstance(includes, list):
        raise ValueError(f'{path}: includes must be an array')
    for include in includes:
        if not valid_path(include) or include == path.name:
            raise ValueError(f'{path}: invalid ownership include')
        # Fragments are flat siblings, preventing recursive include loops.
        fragment = json.loads((path.parent / include).read_text(encoding='utf-8'))
        if (not isinstance(fragment, dict) or fragment.get('version') != 1
                or 'includes' in fragment or not isinstance(fragment.get('files'), dict)):
            raise ValueError(f'{path}: invalid ownership fragment {include}')
        if not isinstance(value.get('files'), dict):
            raise ValueError(f'{path}: files must be an object')
        overlap = set(value['files']).intersection(fragment['files'])
        if overlap:
            raise ValueError(f'{path}: duplicate included ownership paths {sorted(overlap)}')
        value['files'].update(fragment['files'])
    return value


def validate(manifest: dict, paths: set[str]) -> list[str]:
    errors = []
    nodes = manifest.get('files')
    if not isinstance(nodes, dict):
        return ['ownership: files must be an object']
    for path, node in sorted(nodes.items()):
        prefix = f'{path}: '
        if not valid_path(path) or path not in paths:
            errors.append(prefix + 'unknown or unsafe manifest path')
        if not isinstance(node, dict):
            errors.append(prefix + 'ownership record must be an object')
            continue
        for field in ('owner', 'role', 'purpose', 'invariants', 'build_identity'):
            if not isinstance(node.get(field), str) or not node[field].strip():
                errors.append(prefix + 'missing ' + field)
        if node.get('kind') not in KINDS:
            errors.append(prefix + 'unknown ownership kind')
        if type(node.get('reusable')) is not bool:
            errors.append(prefix + 'reusable must be boolean')
        for field in ('public_api', 'tests', 'registrations'):
            if not isinstance(node.get(field), list) or any(
                    not isinstance(v, str) for v in node.get(field, [])):
                errors.append(prefix + field + ' must be a string array')
        for test in node.get('tests', []) if isinstance(node.get('tests'), list) else []:
            if test not in paths:
                errors.append(prefix + 'unknown test path ' + str(test))
        if node.get('kind') in {'vendor', 'generated'}:
            for field in ('provenance', 'policy', 'adapter_boundary'):
                if not isinstance(node.get(field), str) or not node[field].strip():
                    errors.append(prefix + 'missing ' + field)
        edges = node.get('outbound')
        if not isinstance(edges, list):
            errors.append(prefix + 'outbound must be an array')
            continue
        seen = set()
        for edge in edges:
            if not isinstance(edge, dict):
                errors.append(prefix + 'edge must be an object')
                continue
            target = edge.get('target')
            if not isinstance(target, str) or not target:
                errors.append(prefix + 'missing edge target')
                continue
            if target in seen:
                errors.append(prefix + 'duplicate edge ' + target)
            seen.add(target)
            if not target.startswith('external: ') and target not in paths:
                errors.append(prefix + 'unknown edge target ' + target)
            if edge.get('kind') not in EDGE_KINDS:
                errors.append(prefix + 'invalid edge kind')
            if edge.get('kind') == 'declaration' and (
                    edge.get('relation') != 'module-declaration' or not edge.get('evidence', '').strip()):
                errors.append(prefix + 'declaration needs module-declaration relation and evidence')
            if edge.get('usage') not in {'runtime', 'build', 'test'}:
                errors.append(prefix + 'invalid edge usage')
            if not isinstance(edge.get('evidence'), str) or not edge['evidence'].strip():
                errors.append(prefix + 'missing edge evidence')
    return errors


def inbound(files: dict, path: str) -> list[str]:
    return sorted(source for source, node in files.items() if isinstance(node, dict)
                  and isinstance(node.get('outbound'), list)
                  and any(isinstance(e, dict) and e.get('target') == path
                          for e in node['outbound']))
