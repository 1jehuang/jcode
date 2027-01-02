#!/usr/bin/env python3
"""Exhaust finite catalogs against verbatim production Rust policy."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
POLICY = ROOT / 'crates/jcode-base/src/auth/lifecycle.rs'


def function(source, name):
    """Extract one top-level item, retaining its body byte-for-byte."""
    match = re.search(r'^(?:pub(?:\(crate\))? )?fn ' + re.escape(name) + r'\(', source, re.M)
    if not match:
        raise ValueError(f'missing production function: {name}')
    start = match.start()
    # Top-level closing braces are column zero in this source. Do not count
    # braces inside comments, strings, closures or format expressions.
    end = re.search(r'^}', source[match.end():], re.M)
    if not end:
        raise ValueError(f'missing closing brace: {name}')
    return source[start:match.end() + end.end()] + '\n'


def assemble(legacy=False):
    policy = POLICY.read_text()
    models = (ROOT / 'crates/jcode-provider-core/src/models.rs').read_text()
    copilot = (ROOT / 'crates/jcode-base/src/provider/copilot.rs').read_text()
    cursor = (ROOT / 'crates/jcode-base/src/provider/cursor.rs').read_text()
    cursor_default = re.search(r'pub const DEFAULT_MODEL:[^;]+;', cursor)[0]
    retired = (ROOT / 'crates/jcode-provider-copilot/src/lib.rs').read_text()
    builders = (ROOT / 'crates/jcode-base/src/provider/route_builders.rs').read_text()
    constants = '\n'.join(re.search(r'pub const ' + name + r':[^;]+;', models)[0]
                          for name in ('DEFAULT_CLAUDE_MODEL', 'DEFAULT_OPENAI_MODEL', 'CHATGPT_WEB_MODEL'))
    arrays = constants + '\n' + '\n'.join(re.search(r'pub const ' + name + r':.*?^];', models, re.M | re.S)[0]
                       for name in ('ALL_CLAUDE_MODELS', 'ALL_OPENAI_MODELS'))
    model_lookup = ''.join(function(models, name) for name in (
        'normalize_provider_id', 'provider_key_from_hint',
        'provider_for_model_with_hint', 'provider_for_model'))
    model_id = ROOT / 'crates/jcode-provider-core/src/model_id.rs'
    source = f'''#![allow(dead_code)]
mod jcode_provider_core {{
{function(models, 'is_model_picker_placeholder')}
{function(models, 'is_listable_model_name')}
pub mod model_id {{
{model_id.read_text()}
}} }}
use jcode_provider_core::model_id;
use model_routing_policy::{{normalize_model_for_preference, NON_FLAGSHIP_TIER_WORDS}};
{function(builders, 'model_name_is_likely_non_chat')}
{function(builders, 'is_listable_model_name')}
mod copilot {{
{function(retired, 'is_retired_model')}
{function(copilot, 'is_selectable_model_id')}
{function(copilot, 'selectable_route')}
}}
use copilot::selectable_route;
mod provider {{ {arrays} pub mod cursor {{ {cursor_default} }} }}
mod models {{
use crate::provider::{{ALL_CLAUDE_MODELS, ALL_OPENAI_MODELS}};
{model_lookup}
}}
#[derive(Default)] struct AuthActivationResult {{ provider_id: Option<String> }}
struct ModelRoute {{ model: String, provider: String, api_method: String,
 available: bool, detail: String, usage: Option<()>, cheapness: Option<()> }}
// Inputs are canonical provider ids. Alias/auth normalization is outside this proof.
fn normalized_auth_provider_id(id: Option<&str>) -> Option<&str> {{ id }}
'''
    source += function(policy, 'ranked_flagship_for_provider')
    helper = ROOT / 'crates/jcode-provider-core/src/model_routing_policy.rs'
    source += '\nmod model_routing_policy {\n' + helper.read_text() + '\n}\n'
    start = policy.index('const ALL_BEDROCK_MODELS:')
    end = policy.index('\nfn route_matches_activation(')
    source += policy[start:end]
    if legacy:
        # Replace ONLY the parser with its original pre-fix production body.
        original = Path(__file__).with_name('legacy_parser.rs').read_text()
        current_parser = function(source, 'parse_frontier_version_for_family')
        source = source.replace(current_parser.rstrip(),
                                function(original, 'parse_frontier_version_for_family').rstrip(), 1)
    source += (Path(__file__).with_name('catalogs.rs')).read_text()
    source += '\n#[test] fn exhaustive_production_policy() { main(); }\n'
    return source


def run_native(project, runner):
    """Use hosted justrust by default, standalone rustc only when explicit."""
    if runner == 'justrust':
        return subprocess.run(
            ['justrust', 'test', '--manifest-path', 'Cargo.toml', '--release', '--', '--nocapture'],
            cwd=project, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if runner != 'rustc':
        raise ValueError(f'unknown proof runner: {runner}')
    binary = project.resolve() / 'policy-tests'
    compile_run = subprocess.run(
        ['rustc', '--test', '--edition=2024', '-O', 'src/main.rs', '-o', str(binary)],
        cwd=project, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if compile_run.returncode:
        return compile_run
    test_run = subprocess.run([str(binary), '--nocapture'], cwd=project, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return subprocess.CompletedProcess(test_run.args, test_run.returncode,
                                       compile_run.stdout + test_run.stdout)


def validate_results(outcomes, production_log, legacy_log, kani=False):
    """Infrastructure failures and missing assertions are never proof evidence."""
    if outcomes['production'] != 0 or outcomes['legacy-parser'] not in (1, 101):
        raise SystemExit('expected production success and legacy-parser semantic rejection')
    if kani and outcomes.get('kani') != 0:
        raise SystemExit('Kani proof did not pass')
    if not re.search(r'PASS: [1-9][0-9]* ordered catalog/tier checks', production_log):
        raise SystemExit('production test did not report completed exhaustive checks')
    if not all(marker in legacy_log for marker in (
            'NAMED_PROFILE_REGRESSION', 'panicked at', 'exhaustive_production_policy',
            'test result: FAILED.')):
        raise SystemExit('negative control did not reach its semantic assertion')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--artifacts', type=Path)
    parser.add_argument('--kani', action='store_true', help='also symbolically verify bounded production version ordering')
    parser.add_argument('--runner', choices=('justrust', 'rustc'), default='justrust',
                        help='hosted justrust by default; explicit rustc is standalone dependency-free CI mode')
    args = parser.parse_args()
    if args.kani and args.runner != 'justrust':
        parser.error('--kani uses the hosted justrust runner, not standalone rustc CI mode')
    # Hosted mirroring excludes gitignored paths and cannot mirror an external
    # standalone crate. Stage small sources in the checkout, then move retained
    # artifacts to scratch once every remote invocation has finished.
    artifact_parent = ROOT / 'verification/model_routing/.staging'
    artifact_parent.mkdir(exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix='run-', dir=artifact_parent))
    destination = args.artifacts or Path(tempfile.mkdtemp(
        prefix='model-routing-', dir=os.environ.get('JCODE_SCRATCH_DIR')))
    destination = destination.resolve()
    destination.mkdir(parents=True, exist_ok=True)
    source = assemble()
    outcomes = {}
    for name, text in [('production', source), ('legacy-parser', assemble(legacy=True))]:
        project = root / name
        (project / 'src').mkdir(parents=True, exist_ok=True)
        (project / 'Cargo.toml').write_text(
            '[package]\nname="model-routing-proof"\nversion="0.0.0"\nedition="2024"\n[workspace]\n')
        (project / 'src/main.rs').write_text(text)
        run = run_native(project, args.runner)
        (root / f'{name}.log').write_text(run.stdout)
        print(f'=== {name} ===\n{run.stdout}', flush=True)
        outcomes[name] = run.returncode
    if args.kani:
        project = root / 'kani'
        (project / 'src').mkdir(parents=True, exist_ok=True)
        (project / 'Cargo.toml').write_text(
            '[package]\nname="model-routing-kani"\nversion="0.0.0"\nedition="2024"\n[workspace]\n')
        harness = Path(__file__).with_name('version_kani.rs')
        (project / 'src/lib.rs').write_text(
            function(POLICY.read_text(), 'version_cmp') + harness.read_text())
        command = ['justrust', 'verify', '--lib']
        run = subprocess.run(command, cwd=project, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        (root / 'kani.log').write_text(run.stdout)
        print(f'=== kani ===\n{run.stdout}', flush=True)
        outcomes['kani'] = run.returncode
    for artifact in root.iterdir():
        target = destination / artifact.name
        if target.exists():
            raise SystemExit(f'refusing to overwrite retained artifact: {target}')
        shutil.move(str(artifact), str(target))
    root.rmdir()
    root = destination
    report = {'policy_sha256': hashlib.sha256(POLICY.read_bytes()).hexdigest(),
              'generated_source_sha256': hashlib.sha256(source.encode()).hexdigest(),
              'runner': args.runner, 'exit_codes': outcomes, 'artifacts': str(root)}
    (root / 'summary.json').write_text(json.dumps(report, indent=2) + '\n')
    print(json.dumps(report, indent=2))
    validate_results(outcomes, (root / 'production.log').read_text(),
                     (root / 'legacy-parser.log').read_text(), kani=args.kani)


if __name__ == '__main__':
    main()
