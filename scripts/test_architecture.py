# Purpose: Exercise architecture gates against isolated Git fixtures and live package files.
# Invariants: Fixtures own temporary directories and never touch user settings.
# Outbound module/file tree:
# scripts/test_architecture.py
# ├── external: copy [test]
# ├── external: datetime [test]
# ├── external: json [test]
# ├── external: pathlib [test]
# ├── external: subprocess [test]
# ├── external: tempfile [test]
# ├── external: unittest [test]
# ├── scripts/architecture/check.py
# ├── scripts/architecture/cohorts.py
# ├── scripts/architecture/edges.py
# ├── scripts/architecture/extraction_ledger.py
# ├── scripts/architecture/graph.py
# ├── scripts/architecture/headers.py
# ├── scripts/architecture/inventory.py
# ├── scripts/architecture/ledger.py
# ├── scripts/architecture/manifest.py
# ├── scripts/architecture/physical_lines.py
# ├── scripts/architecture/render_headers.py
# ├── scripts/architecture/rust_edges.py
# └── scripts/architecture/scope.py
import copy
from datetime import date
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

from scripts.architecture import check, cohorts, edges, extraction_ledger, graph, headers, inventory, ledger, manifest, physical_lines, render_headers, rust_edges, scope


def node(**updates):
    value = {'owner': 'fixture-owner', 'kind': 'first-party', 'role': 'fixture parser',
             'build_identity': 'fixture', 'purpose': 'Parse a fixture revision before mutation.',
             'invariants': 'Revision validation precedes any write.', 'reusable': True,
             'public_api': ['parse'], 'tests': [], 'registrations': [], 'outbound': []}
    value.update(updates)
    return value


def source(path, record, consumers=(), prefix='# '):
    return '\n'.join(prefix + line for line in headers.expected(path, record, list(consumers))) + '\n'


class ArchitectureTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='jcode-architecture-test-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.git('init', '-q')

    def git(self, *args):
        return subprocess.run(['git', *args], cwd=self.root, check=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def put(self, path, data):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data.encode() if isinstance(data, str) else data)
        self.git('add', '--', path)

    def test_physical_bytes(self):
        for data, count in [(b'', 0), (b'x', 1), (b'\n', 1), (b'x\n', 1),
                            (b'\r\n\r\n', 2), (b'a\rb', 1), (b'a\x0bb', 1),
                            (b'\xff\nlast', 2)]:
            self.assertEqual(physical_lines.physical_lines(data), count)

    def test_tracked_missing_unknown_newline_and_untracked(self):
        self.put('a\nb.mjs', 'export const x = 1;\n')
        self.put('mystery.weird', 'data')
        self.put('gone.py', 'x = 1')
        (self.root / 'gone.py').unlink()
        (self.root / 'untracked.py').write_text('ignored')
        records = inventory.inventory(self.root)
        self.assertEqual([r['path'] for r in records], ['a\nb.mjs', 'gone.py', 'mystery.weird'])
        self.assertEqual(records[0]['language'], 'javascript')
        self.assertIn('missing', records[1]['error'])
        self.assertEqual(records[2]['classification'], 'unknown')

    def test_symlink_not_followed(self):
        self.put('target.py', 'secret = 42')
        (self.root / 'link.py').symlink_to('target.py')
        self.git('add', 'link.py')
        record = inventory.inventory(self.root)[0]
        self.assertIn('symlink', record['error'])
        self.assertIsNone(record['sha256'])

    def test_real_git_fixture_passes_then_stale_header_fails(self):
        record = node()
        self.put('parser.py', source('parser.py', record) + 'def parse():\n    return 1\n')
        owners = {'version': 1, 'files': {'parser.py': record}}
        report = check.check(self.root, owners, {'version': 1, 'files': {}})
        self.assertEqual(report['errors'], [])
        self.assertEqual(report, check.check(self.root, owners, {'version': 1, 'files': {}}))
        self.put('parser.py', (self.root / 'parser.py').read_text().replace('Revision validation', 'Late validation'))
        self.assertTrue(any('stale' in e for e in check.check(self.root, owners, {'files': {}})['errors']))

    def test_rust_license_shebang_and_code_before_header(self):
        record = node()
        text = '// Copyright fixture author\n' + source('a.rs', record, prefix='//! ')
        self.assertEqual(headers.verify(text, 'rust', 'a.rs', record, []), [])
        self.assertTrue(headers.verify('fn main() {}\n' + text, 'rust', 'a.rs', record, []))
        py = '#!/usr/bin/env python3\n# coding: utf-8\n' + source('a.py', record)
        self.assertEqual(headers.verify(py, 'python', 'a.py', record, []), [])

    def test_reverse_edges_and_extra_header_entry(self):
        record = node()
        text = source('a.py', record, ['consumer.py'])
        self.assertEqual(headers.verify(text, 'python', 'a.py', record, ['consumer.py']), [])
        self.assertTrue(headers.verify(text + '# └── extra.py\n', 'python', 'a.py', record, ['consumer.py']))
        consumer = node(outbound=[{'target': 'a.py'}])
        self.assertEqual(manifest.inbound({'a.py': record, 'consumer.py': consumer}, 'a.py'), ['consumer.py'])

    def test_unknown_owner_and_large_legacy_fail(self):
        self.put('legacy.rs', 'fn old() {}\n' * 501)
        report = check.check(self.root, {'version': 1, 'files': {}}, {'version': 1, 'files': {}})
        self.assertTrue(any('unknown source ownership' in e for e in report['errors']))
        self.assertTrue(any('without reviewed' in e for e in report['errors']))

    def test_vendor_requires_provenance_not_lexical_exemption(self):
        self.put('vendor/upstream.rs', 'fn upstream() {}\n')
        report = check.check(self.root, {'files': {}}, {'files': {}})
        self.assertTrue(any('ownership' in e for e in report['errors']))
        record = node(kind='vendor')
        errors = manifest.validate({'files': {'vendor/upstream.rs': record}}, {'vendor/upstream.rs'})
        self.assertTrue(any('provenance' in e for e in errors))
        record.update(provenance='upstream commit abc', policy='retain license and source',
                      adapter_boundary='local adapter handles integration')
        report = check.check(self.root, {'files': {'vendor/upstream.rs': record}}, {'files': {}})
        self.assertEqual(report['errors'], [])

    def test_bad_metadata_and_paths(self):
        for value in ['../escape.py', '/tmp/a.py', 'a/./b.py', 'a//b.py', 'a\\b.py']:
            self.assertFalse(manifest.valid_path(value))
        self.assertTrue(manifest.validate({'files': {'a.py': None}}, {'a.py'}))
        record = node(outbound=[{'target': 'missing.py', 'kind': 'guess', 'usage': 'runtime'}])
        self.assertGreaterEqual(len(manifest.validate({'files': {'a.py': record}}, {'a.py'})), 3)

    def test_import_candidates_omit_strings_and_comments(self):
        text = '# import fake\nx = "import fake2"\nfrom . import leaf\nimport os as alias\n'
        found = edges.candidates(text, 'python')
        self.assertEqual([c['module'] for c in found], ['.leaf', 'os'])
        self.assertEqual(edges.uncovered_python(found, [{'evidence': 'import:os'}]), ['.leaf'])
        self.assertEqual(edges.candidates('include!("generated.rs");', 'rust')[0]['kind'], 'include')

    def test_extraction_expiry_hash_owner_and_bound(self):
        record = {'path': 'big.rs', 'physical_lines': 501, 'sha256': 'abc',
                  'owner': 'fixture-owner', 'ownership_kind': 'first-party'}
        decision = {field: 'reviewed evidence' for field in extraction_ledger.REQUIRED}
        decision.update(owner='fixture-owner', sha256='abc', disposition='bounded-exception',
                        reason='single generated protocol table', rereview_trigger='generator changes',
                        max_lines=501, expires='2030-01-01')
        self.assertEqual(extraction_ledger.validate([record], {'files': {'big.rs': decision}}, date(2026, 1, 1)), [])
        for field, value in [('sha256', 'old'), ('owner', 'wrong'), ('max_lines', 500),
                             ('expires', '2020-01-01'), ('disposition', 'extract')]:
            changed = dict(decision, **{field: value})
            self.assertTrue(extraction_ledger.validate([record], {'files': {'big.rs': changed}}, date(2026, 1, 1)))

    def test_graph_cycles_and_forbidden_edges(self):
        a = node(owner='ui', outbound=[{'target': 'b.py'}])
        b = node(owner='domain', outbound=[{'target': 'a.py'}])
        result = graph.analyze({'a.py': a, 'b.py': b}, {'reject_cycles': True,
            'forbidden': [{'from_owner': 'domain', 'to_owner': 'ui', 'reason': 'domain cannot import UI'}]})
        self.assertEqual(result['cycles'], [['a.py', 'b.py']])
        self.assertEqual(len(result['errors']), 2)
        self.assertEqual(graph.analyze({'a.py': node()}, {})['cycles'], [])

    def test_source_cannot_be_artifact_and_imports_need_evidence(self):
        record = node(kind='artifact')
        self.put('a.py', source('a.py', record) + 'import os\n')
        owners = {'files': {'a.py': record}}
        report = check.check(self.root, owners, {'files': {}})
        self.assertTrue(any('cannot use artifact' in e for e in report['errors']))
        record['kind'] = 'first-party'
        report = check.check(self.root, owners, {'files': {}})
        self.assertTrue(any('undeclared Python import os' in e for e in report['errors']))

    def test_changed_from_tracks_index_additions_and_worktree(self):
        self.put('base.py', 'x = 1\n')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                 'commit', '-qm', 'fixture baseline')
        self.put('new.py', 'x = 2\n')
        (self.root / 'base.py').write_text('x = 3\n')
        (self.root / 'untracked.py').write_text('ignored')
        selected, resolved = scope.changed_paths(self.root, 'HEAD', inventory.tracked_paths(self.root))
        self.assertEqual(selected, ['base.py', 'new.py'])
        self.assertEqual(len(resolved), 40)
        with self.assertRaises(ValueError):
            scope.changed_paths(self.root, 'missing-revision', [])

    def test_scope_preserves_global_errors_and_rejects_touching_cycles(self):
        report = {'files': [{'path': 'a.py'}, {'path': 'legacy.py'}],
                  'errors': ['legacy.py: unknown source ownership', 'a.py: stale header',
                             'other.py: unknown classification'],
                  'summary': {}, 'graph': {'cycles': [['a.py', 'b.py']]}}
        result = scope.apply(report, ['a.py'], ['global invalid manifest', 'other.py: unknown classification'])
        self.assertIn('global invalid manifest', result['errors'])
        self.assertIn('other.py: unknown classification', result['errors'])
        self.assertTrue(any(e.startswith('dependency cycle:') for e in result['errors']))
        self.assertNotIn('legacy.py: unknown source ownership', result['errors'])
        self.assertIn('legacy.py: unknown source ownership', result['release_errors'])

    def test_rust_literal_path_resolution(self):
        text = '#[path = "fixture.rs"]\nmod tests;\nmod child;\ninclude_str!("data.json");'
        known = {'src/fixture.rs', 'src/foo/child.rs', 'src/data.json'}
        targets, unknown = rust_edges.resolve(text, 'src/foo.rs', known)
        self.assertEqual(targets, sorted(known))
        self.assertEqual(unknown, [])
        self.assertEqual(len(rust_edges.verify(text, 'src/foo.rs', known, [])), 3)

    def test_renderer_preserves_rust_inner_attribute(self):
        text = '#![cfg_attr(test, allow(dead_code))]\nfn run() {}\n'
        rendered = render_headers.render(text, 'a.rs', node(), [])
        self.assertTrue(rendered.endswith(text))
        self.assertEqual(headers.verify(rendered, 'rust', 'a.rs', node(), []), [])
        self.assertEqual(render_headers.render(rendered, 'a.rs', node(), []), rendered)
        with self.assertRaises(ValueError):
            render_headers.render('#!/usr/bin/python3\npass\n', 'a.py', node(), [])

    def test_renderer_preserves_body_and_refuses_license(self):
        text = '//! Old reviewed prose\nfn run() {}\n'
        rendered = render_headers.render(text, 'a.rs', node(), [])
        self.assertTrue(rendered.endswith('fn run() {}\n'))
        self.assertEqual(headers.verify(rendered, 'rust', 'a.rs', node(), []), [])
        with self.assertRaises(ValueError):
            render_headers.render('//! Copyright owner\nfn run() {}', 'a.rs', node(), [])

    def test_declarations_and_test_edges_preserve_reference_graph(self):
        declaration = {'target': 'child.rs', 'kind': 'declaration', 'usage': 'runtime',
                       'relation': 'module-declaration', 'evidence': 'mod child;'}
        files = {'lib.rs': node(outbound=[declaration]),
                 'child.rs': node(outbound=[{'target': 'lib.rs', 'kind': 'static', 'usage': 'runtime'}])}
        result = graph.analyze(files, {'reject_cycles': True})
        self.assertEqual(result['cycles'], [])
        self.assertEqual(result['references']['lib.rs'], ['child.rs'])
        files['lib.rs']['outbound'][0] = dict(declaration, kind='static')
        self.assertEqual(graph.analyze(files, {})['cycles'], [['child.rs', 'lib.rs']])
        files['lib.rs']['outbound'][0] = dict(declaration, kind='static', usage='test')
        self.assertEqual(graph.analyze(files, {})['cycles'], [])

    def test_relative_rust_include_normalization(self):
        targets, unresolved = rust_edges.resolve('include_str!("../../docs/input.json");',
                                                 'src/child/tests.rs', {'docs/input.json'})
        self.assertEqual(targets, ['docs/input.json'])
        self.assertEqual(unresolved, [])
        self.assertIsNone(rust_edges.normalize('../escape'))

    def test_exact_workflow_override_and_invalid_masking(self):
        path = '.github/workflows/fixture.yml'
        record = node(classification='code', language='yaml')
        self.put(path, source(path, record) + 'name: Fixture\n')
        report = check.check(self.root, {'files': {path: record}}, {'files': {}})
        self.assertEqual(report['errors'], [])
        self.assertEqual(report['files'][0]['classification'], 'code')
        self.put('mystery.unknown', 'content')
        report = check.check(self.root, {'files': {'mystery.unknown': record}}, {'files': {}})
        self.assertTrue(any('invalid explicit workflow' in e for e in report['global_errors']))
        self.assertTrue(any('unknown classification' in e for e in report['errors']))

    def test_repository_package_headers_and_imports(self):
        root = Path(__file__).resolve().parents[1]
        owners = manifest.load(root / 'architecture/module-ownership.json')
        paths = sorted(set(owners['files']) | set(inventory.tracked_paths(root)))
        # New files need not yet be staged by the integrating parent.
        ledger = manifest.load(root / 'architecture/extraction-decisions.json')
        report = check.check(root, owners, ledger, paths=paths)
        owned = set(owners['files'])
        self.assertEqual([e for e in report['errors'] if e.split(': ', 1)[0] in owned], [])
        self.assertTrue(all((r['physical_lines'] or 0) <= 500 for r in report['files']
                            if r['path'].startswith('scripts/architecture/') or r['path'] == 'scripts/test_architecture.py'))

    def inventory_repo(self, rules=None):
        doc = {'version': 1, 'reviewed': 'fixture review',
               'cohorts': {'phase00-fixture': {'phase': '00', 'evidence': 'fixture cohort'},
                           'phase00-vendor': {'phase': '00', 'evidence': 'fixture vendor'}},
               'vendor_policies': {'up': {f: 'fixture ' + f for f in cohorts.POLICY_FIELDS}},
               'rules': rules if rules is not None else [
                   {'patterns': ['vendor/up/**'], 'cohort': 'phase00-vendor',
                    'classification': 'vendor', 'vendor_policy': 'up'},
                   {'patterns': ['architecture/**', 'docs/**', 'src/**'], 'cohort': 'phase00-fixture'}]}
        for name, value in [('module-ownership', {'version': 1, 'files': {}}),
                            ('extraction-decisions', {'version': 1, 'files': {}}),
                            ('dependency-boundaries', {'version': 1}), ('inventory-cohorts', doc)]:
            self.put(f'architecture/{name}.json', json.dumps(value))
        self.put('docs/a.md', 'alpha\n')

    def run_check(self, *args):
        output = self.root / '.git' / 'report.json'
        status = check.main(['--root', str(self.root), '--output', str(output), *args])
        return status, json.loads(output.read_text())

    def test_ledger_fresh_incremental_rename_delete(self):
        self.inventory_repo()
        status, report = self.run_check()
        self.assertEqual(status, 1)
        self.assertTrue(any(e.startswith('inventory ledger: missing') for e in report['global_errors']))
        status, report = self.run_check('--write-ledger')
        self.assertEqual((status, report['errors']), (0, []))
        self.put('architecture/inventory-ledger.json', (self.root / 'architecture/inventory-ledger.json').read_bytes())
        # Staging the ledger adds its own row, so the first tracked commit needs one regeneration.
        self.assertIn('architecture/inventory-ledger.json: missing inventory ledger row',
                      self.run_check()[1]['errors'][0])
        self.run_check('--write-ledger')
        first = (self.root / 'architecture/inventory-ledger.json').read_text()
        self.assertEqual(self.run_check()[1]['errors'], [])
        self.assertEqual((self.run_check('--write-ledger'), first), (self.run_check('--write-ledger'),
                         (self.root / 'architecture/inventory-ledger.json').read_text()))
        self.assertIn('["docs/a.md", "doc", "md", "repository", "phase00-fixture", "00", "phase00-fixture", 1, '
                      '"not-required", "not-applicable"]', first)
        self.put('docs/a.md', 'alpha\nbeta\n')
        status, report = self.run_check('--only', 'docs/a.md')
        self.assertEqual(status, 1)
        self.assertEqual([e.split(',')[0] for e in report['errors']], ['docs/a.md: stale inventory ledger row'])
        self.run_check('--write-ledger')
        second = (self.root / 'architecture/inventory-ledger.json').read_text()
        self.assertEqual(len(set(first.splitlines()) ^ set(second.splitlines())), 2)
        self.git('mv', 'docs/a.md', 'docs/b.md')
        report = self.run_check('--only', 'docs/b.md')[1]
        self.assertIn('docs/b.md: missing inventory ledger row', [e.split(',')[0] for e in report['errors']])
        self.assertTrue(any('removed path docs/a.md' in e for e in report['global_errors']))
        self.run_check('--write-ledger')
        self.git('rm', '-qf', 'docs/b.md')
        report = self.run_check('--only', 'architecture/inventory-cohorts.json')[1]
        self.assertTrue(any('removed path docs/b.md' in e for e in report['errors']))

    def ratchet_repo(self):
        """Baseline commit with one governed file and one 600-line headerless legacy file."""
        self.inventory_repo()
        record = node()
        self.put('architecture/module-ownership.json', json.dumps({'version': 1, 'files': {'src/gov.py': record}}))
        self.put('src/gov.py', source('src/gov.py', record) + 'def parse():\n    return 1\n')
        self.put('src/legacy.py', 'x = 1\n' * 600)
        self.run_check('--write-ledger')
        self.git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                 'commit', '-qm', 'fixture baseline')

    def test_ratchet_keeps_every_rule_for_governed_change(self):
        self.ratchet_repo()
        self.put('src/gov.py', (self.root / 'src/gov.py').read_text().replace('Revision validation', 'Late validation'))
        status, report = self.run_check('--changed-from', 'HEAD', '--ratchet')
        self.assertEqual(status, 1)
        self.assertTrue(any(e.startswith('src/gov.py: stale') for e in report['errors']))
        self.assertEqual(report['ratchet']['governed'], ['src/gov.py'])

    def test_ratchet_passes_legacy_modification_and_rename(self):
        self.ratchet_repo()
        self.put('src/legacy.py', 'x = 1\n' * 601)
        self.assertEqual(self.run_check('--changed-from', 'HEAD')[0], 1)
        status, report = self.run_check('--changed-from', 'HEAD', '--ratchet')
        self.assertEqual((status, report['errors']), (0, []))
        self.git('mv', 'src/legacy.py', 'src/moved.py')
        status, report = self.run_check('--changed-from', 'HEAD', '--ratchet')
        self.assertEqual((status, report['errors'], report['ratchet']['added']), (0, [], []))
        with self.assertRaises(SystemExit):
            check.main(['--root', str(self.root), '--ratchet'])

    def test_ratchet_rejects_added_headerless_file(self):
        self.ratchet_repo()
        self.put('src/new.py', 'x = 1\n')
        status, report = self.run_check('--changed-from', 'HEAD', '--ratchet')
        self.assertEqual((status, report['errors']), (1, ['src/new.py: missing first-comment Purpose header']))

    def test_ratchet_rejects_added_large_file_without_decision(self):
        self.ratchet_repo()
        self.put('src/big.py', '# Purpose: Fixture table.\n' + 'x = 1\n' * 600)
        status, report = self.run_check('--changed-from', 'HEAD', '--ratchet')
        self.assertEqual((status, report['errors']),
                         (1, ['src/big.py: >500 physical lines without reviewed extraction decision']))

    def test_unknown_owner_and_classification_fail_while_debt_is_named(self):
        self.inventory_repo()
        self.put('loose.txt', 'x\n')
        self.put('stray.py', 'x = 1\n')
        self.put('docs/blob.weird', 'x')
        self.put('src/tool.py', 'x = 1\n')
        status, report = self.run_check('--write-ledger')
        self.assertEqual(status, 1)
        self.assertIn('loose.txt: unknown ownership, no inventory cohort rule', report['errors'])
        self.assertIn('stray.py: unknown source ownership', report['errors'])
        self.assertIn('docs/blob.weird: unknown classification', report['global_errors'])
        self.assertIn('src/tool.py: per-file ownership record pending in cohort phase00-fixture (M2 remediation debt)',
                      report['errors'])
        counts = report['summary']['categories']
        self.assertEqual((counts['unknown_ownership'], counts['record_debt'], counts['header_debt']), (2, 1, 2))
        report = self.run_check('--only', 'src/tool.py')[1]
        self.assertIn('src/tool.py: missing first-comment Purpose header', report['errors'])
        self.assertTrue(any('M2 remediation debt' in e for e in report['errors']))

    def test_vendor_only_from_explicit_reviewed_rule(self):
        self.inventory_repo()
        self.put('vendor/up/lib.rs', 'fn up() {}\n')
        self.put('src/vendor/copy.rs', 'fn copy() {}\n')
        report = self.run_check('--write-ledger')[1]
        found = {f['path']: f['inventory'] for f in report['files']}
        self.assertEqual((found['vendor/up/lib.rs']['classification'], found['vendor/up/lib.rs']['vendor_policy']),
                         ('vendor', 'up'))
        self.assertEqual(found['src/vendor/copy.rs']['classification'], 'code')
        record = node(kind='vendor', provenance='p', policy='q', adapter_boundary='r')
        owners = {'version': 1, 'files': {'src/vendor/copy.rs': record}}
        doc = cohorts.load(self.root / 'architecture/inventory-cohorts.json')
        result = check.check(self.root, owners, {'files': {}}, cohort_rules=doc)
        self.assertIn('src/vendor/copy.rs: ownership kind vendor needs matching reviewed cohort classification',
                      result['errors'])
        for broken in [{'classification': 'vendor'}, {'classification': 'generated'},
                       {'classification': 'code', 'vendor_policy': 'up'}]:
            bad = dict(doc, rules=[dict({'patterns': ['x/**'], 'cohort': 'phase00-fixture'}, **broken)])
            self.assertTrue(cohorts.validate(bad))
        self.assertTrue(cohorts.validate(dict(doc, cohorts={'phase03-x': {'phase': '03', 'evidence': 'guess'}})))
        self.assertTrue(cohorts.glob('a/*.md').fullmatch('a/b.md'))
        self.assertFalse(cohorts.glob('*.md').fullmatch('a/b.md'))


if __name__ == '__main__':
    unittest.main()
