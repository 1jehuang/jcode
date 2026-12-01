# Purpose: Assign every tracked path a reviewed classification, build identity and owner cohort.
# Invariants: Rules match in file order; vendor and generated status come only from explicit rules.
# Outbound module/file tree:
# scripts/architecture/cohorts.py
# ├── external: json [runtime]
# ├── external: pathlib [runtime]
# └── external: re [runtime]
# Inbound consuming file tree:
# scripts/architecture/cohorts.py
# ├── scripts/architecture/check.py
# └── scripts/test_architecture.py
from __future__ import annotations
import json
from pathlib import Path, PurePosixPath
import re

PHASES = {f'{n:02d}' for n in range(9)}
CODE_CLASSES = {'code', 'test', 'fixture', 'generated', 'generator', 'build-script', 'schema',
                'sql', 'template', 'vendor'}
ARTIFACT_CLASSES = {'doc', 'config', 'asset', 'fixture', 'generated', 'schema', 'template', 'vendor'}
POLICY_FIELDS = ('upstream', 'license', 'provenance', 'policy', 'adapter_boundary')
CONFIG_SUFFIXES = {'.json', '.toml', '.yml', '.yaml', '.lock', '.service', '.timer'}
CONFIG_NAMES = {'.gitignore', '.gitattributes', '.gitkeep'}
DOC_NAMES = {'LICENSE', 'COPYING', 'NOTICE'}


def glob(pattern: str):
    """`**` crosses directories, `*` and `?` stay inside one path segment."""
    out, i = '', 0
    while i < len(pattern):
        if pattern.startswith('**/', i):
            out, i = out + '(?:.*/)?', i + 3
        elif pattern.startswith('**', i):
            out, i = out + '.*', i + 2
        else:
            out += {'*': '[^/]*', '?': '[^/]'}.get(pattern[i], re.escape(pattern[i]))
            i += 1
    return re.compile(out)


def _text(value):
    return isinstance(value, str) and bool(value.strip())


def validate(doc) -> list[str]:
    if not isinstance(doc, dict) or doc.get('version') != 1 or not _text(doc.get('reviewed')):
        return ['cohorts: expected version 1 object with reviewed provenance']
    errors = []
    cohorts, policies, rules = doc.get('cohorts'), doc.get('vendor_policies'), doc.get('rules')
    if not isinstance(cohorts, dict) or not isinstance(policies, dict) or not isinstance(rules, list):
        return ['cohorts: cohorts and vendor_policies must be objects, rules an array']
    for name, cohort in sorted(cohorts.items()):
        phase = cohort.get('phase') if isinstance(cohort, dict) else None
        if phase not in PHASES or not _text(cohort.get('evidence')):
            errors.append(f'cohort {name}: needs phase 00-08 and evidence')
        elif phase != '00' and f'harmonizationplan/{phase}-' not in cohort['evidence']:
            errors.append(f'cohort {name}: domain corridor evidence must cite its phase document')
        elif not name.startswith(f'phase{phase}-'):
            errors.append(f'cohort {name}: name must start with phase{phase}-')
    for name, policy in sorted(policies.items()):
        if not isinstance(policy, dict) or not all(_text(policy.get(f)) for f in POLICY_FIELDS):
            errors.append(f'vendor policy {name}: needs ' + ', '.join(POLICY_FIELDS))
    for index, rule in enumerate(rules):
        prefix = f'cohort rule {index}: '
        if not isinstance(rule, dict) or rule.get('cohort') not in cohorts:
            errors.append(prefix + 'unknown cohort')
            continue
        patterns = rule.get('patterns')
        if not isinstance(patterns, list) or not patterns or not all(_text(p) for p in patterns):
            errors.append(prefix + 'patterns must be a nonempty string array')
        kind = rule.get('classification')
        if kind is not None and kind not in CODE_CLASSES | ARTIFACT_CLASSES:
            errors.append(prefix + 'unknown classification')
        if (kind == 'vendor') != ('vendor_policy' in rule):
            errors.append(prefix + 'vendor classification and vendor_policy go together')
        if 'vendor_policy' in rule and rule['vendor_policy'] not in policies:
            errors.append(prefix + 'unknown vendor policy')
        if (kind == 'generated') != _text(rule.get('generator')):
            errors.append(prefix + 'generated classification requires exactly one named generator')
        if 'build_identity' in rule and not _text(rule['build_identity']):
            errors.append(prefix + 'build_identity must be nonempty')
    return errors


def load(path: Path) -> dict:
    doc = json.loads(path.read_text(encoding='utf-8'))
    errors = validate(doc)
    if errors:
        raise ValueError(f'{path}: ' + '; '.join(errors))
    return doc


def build_identities(root: Path, paths: list[str]) -> dict[str, str]:
    """Map manifest directories to their Cargo package or npm package name."""
    found = {}
    for path in paths:
        name = PurePosixPath(path).name
        if name not in {'Cargo.toml', 'package.json'} or not (root / path).is_file():
            continue
        text = (root / path).read_text(encoding='utf-8', errors='replace')
        if name == 'package.json':
            try:
                package = json.loads(text).get('name')
            except (ValueError, AttributeError):
                package = None
        else:
            match = re.search(r'^\[package\][^\[]*?^name\s*=\s*"([^"]+)"', text, re.M | re.S)
            package = match and match.group(1)
        if package:
            found[str(PurePosixPath(path).parent)] = package
    return found


def derive(record: dict) -> str:
    parts = PurePosixPath(record['path']).parts
    name, kind = parts[-1], record['classification']
    stem = name.split('.', 1)[0]
    testlike = (any(p in {'tests', 'test'} or p.endswith('_tests') for p in parts[:-1])
                or stem.startswith('test_') or stem.endswith(('_test', '_tests')) or '.test.' in name)
    if kind == 'unknown':
        return 'unknown'
    if any(p in {'fixtures', 'testdata'} for p in parts) or (kind == 'artifact' and testlike):
        return 'fixture'
    if kind == 'code':
        return ('test' if testlike else 'build-script' if name == 'build.rs' else
                'sql' if record['language'] == 'sql' else 'schema' if record['language'] == 'protobuf'
                else 'template' if record['language'] == 'embedded-source' else 'code')
    suffix = PurePosixPath(name).suffix.lower()
    if suffix in {'.md', '.txt'} or name in DOC_NAMES:
        return 'doc'
    return 'config' if suffix in CONFIG_SUFFIXES or name in CONFIG_NAMES else 'asset'


def assign(root: Path, records: list[dict], doc: dict) -> dict[str, dict]:
    """Return one assignment per path; `errors` lists path-scoped rule conflicts."""
    tracked = {r['path'] for r in records}
    builds = build_identities(root, sorted(tracked))
    rules = [([glob(p) for p in rule['patterns']], rule) for rule in doc['rules']]
    result = {}
    for record in records:
        path = record['path']
        rule = next((rule for regexes, rule in rules if any(r.fullmatch(path) for r in regexes)), None)
        suffix = PurePosixPath(path).suffix.lower().lstrip('.')
        language = record.get('language') or suffix or 'none'
        parent = PurePosixPath(path).parent
        build = next((builds[str(d)] for d in [parent, *parent.parents] if str(d) in builds), 'repository')
        entry = {'classification': derive(record), 'language': language, 'build_identity': build,
                 'cohort': None, 'phase': None, 'errors': []}
        if rule:
            entry['build_identity'] = rule.get('build_identity', build)
            entry['cohort'] = rule['cohort'].replace('{build}', entry['build_identity']).replace(
                '{language}', language)
            entry['phase'] = doc['cohorts'][rule['cohort']]['phase']
            explicit = rule.get('classification')
            allowed = {'code': CODE_CLASSES, 'artifact': ARTIFACT_CLASSES}.get(record['classification'], set())
            if explicit and explicit not in allowed:
                entry['errors'].append(f'{path}: cohort classification {explicit} conflicts with '
                                       f'{record["classification"]} inventory')
            elif explicit:
                entry['classification'] = explicit
            for field in ('vendor_policy', 'generator'):
                if field in rule:
                    entry[field] = rule[field]
            generator = rule.get('generator', 'external: ')
            if not generator.startswith('external: ') and generator not in tracked:
                entry['errors'].append(f'{path}: generator {generator} is not tracked')
        result[path] = entry
    return result
