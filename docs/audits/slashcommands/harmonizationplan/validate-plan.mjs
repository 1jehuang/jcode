// Purpose: validate phase ownership, dependency ordering and local planning links, then generate command coverage navigation.
// Outbound module/file tree:
// validate-plan.mjs
// ├── Node standard library: fs, path, url
// ├── command-ownership.json
// ├── milestone-graph.json
// ├── ../jcode-evidence/registry.json
// └── ../commands/*.md and phase/research Markdown evidence
// Inbound consuming file tree:
// validate-plan.mjs
// ├── README.md reproduction instructions
// └── COMMAND-COVERAGE.md generated navigation
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(fileURLToPath(import.meta.url));
const auditRoot = path.resolve(root, '..');
const owners = JSON.parse(readFileSync(path.join(root, 'command-ownership.json')));
const graph = JSON.parse(readFileSync(path.join(root, 'milestone-graph.json')));
const nativeRegistry = JSON.parse(readFileSync(path.join(auditRoot, 'jcode-evidence/registry.json')));
const expectedPhases = [...owners.execution_order.parallel_preparation, ...owners.execution_order.serial_barriers];
const errors = [];
const warnings = [];
const writeCoverage = process.argv.includes('--write-coverage');
const coverageTarget = path.join(root, 'COMMAND-COVERAGE.md');
const byReport = new Map();
const auditReports = readdirSync(path.join(auditRoot, 'commands')).filter(file => file.endsWith('.md')).sort();
for (const [phase, reports] of Object.entries(owners.primary_phases)) {
  if (!expectedPhases.includes(phase)) errors.push(`Unknown owning phase ${phase}`);
  for (const report of reports) {
    if (byReport.has(report)) errors.push(`Duplicate owner for ${report}`);
    byReport.set(report, phase);
    if (!auditReports.includes(report + '.md')) errors.push(`Unknown audit report ${report}`);
  }
}
for (const file of auditReports) if (!byReport.has(file.slice(0, -3))) errors.push(`Missing owner for ${file}`);
const nativeNames = new Set(nativeRegistry.commands.map(command => command.name));
const nativeOwners = new Map();
for (const [phase, commands] of Object.entries(owners.native_command_phases ?? {})) {
  if (!expectedPhases.includes(phase)) errors.push(`Unknown native owning phase ${phase}`);
  for (const command of commands) {
    if (nativeOwners.has(command)) errors.push(`Duplicate native owner for ${command}`);
    if (!nativeNames.has(command)) errors.push(`Unknown native registration ${command}`);
    nativeOwners.set(command, phase);
  }
}
for (const command of nativeNames) if (!nativeOwners.has(command)) errors.push(`Missing native preservation owner for ${command}`);
for (const file of expectedPhases) {
  const target = path.join(root, file);
  if (!existsSync(target)) { errors.push(`Missing phase ${file}`); continue; }
  const text = readFileSync(target, 'utf8');
  for (const report of owners.primary_phases[file] ?? []) {
    const audit = readFileSync(path.join(auditRoot, 'commands', report + '.md'), 'utf8');
    const metadata = audit.match(/^Claude commands:\s*(.+)$/m)?.[1] ?? '';
    const spellings = [...metadata.matchAll(/\/[a-z_?][\w:?-]*/g)].map(match => match[0]);
    if (spellings.length && !spellings.some(spelling => text.includes(spelling))) errors.push(`${file}: assigned report ${report} has no explicit command disposition`);
  }
  for (const [requirement, expression] of [
    ['modularity and line review', /500/],
    ['purpose header rule', /purpose|functionality/i],
    ['outbound tree rule', /outbound/i],
    ['inbound consumers rule', /inbound|consuming/i],
    ['production acceptance', /acceptance|qualification/i],
    ['dependency or handoff', /depend|handoff|milestone/i],
    ['recovery or rollback', /rollback|recover/i],
  ]) if (!expression.test(text)) errors.push(`${file}: missing ${requirement}`);
  if (/TODO|TBD|PLACEHOLDER/.test(text)) errors.push(`${file}: unfinished placeholder`);
  if (text.includes('\u2014')) warnings.push(`${file}: contains em dash`);
}
const nodes = new Map();
for (const node of graph.milestones) {
  if (nodes.has(node.id)) errors.push(`Duplicate milestone ${node.id}`);
  nodes.set(node.id, node);
  if (!expectedPhases.some(file => file.startsWith(node.phase + '-'))) errors.push(`Milestone ${node.id}: unknown phase ${node.phase}`);
}
const visiting = new Set();
const done = new Set();
const order = [];
function visit(id, trail = []) {
  if (!nodes.has(id)) { errors.push(`Unknown milestone dependency ${id}`); return; }
  if (visiting.has(id)) { errors.push(`Dependency cycle ${[...trail, id].join(' -> ')}`); return; }
  if (done.has(id)) return;
  visiting.add(id);
  for (const dependency of nodes.get(id).depends_on) visit(dependency, [...trail, id]);
  visiting.delete(id);
  done.add(id);
  order.push(id);
}
for (const id of nodes.keys()) visit(id);
for (const id of Object.keys(graph.handoff_mapping ?? {})) if (!nodes.has(id)) errors.push(`Handoff mapping references unknown milestone ${id}`);
for (const node of nodes.values()) {
  if (Number(node.phase) > 8 || node.id === 'M3') continue;
  for (const dependency of node.depends_on) {
    if (nodes.has(dependency) && Number(nodes.get(dependency).phase) > 8) errors.push(`Pre-cutover milestone ${node.id} waits on serial barrier ${dependency}`);
  }
}
let checkedLinks = 0;
const markdown = [];
function walk(directory) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const target = path.join(directory, entry.name);
    if (entry.isDirectory()) walk(target);
    else if (entry.name.endsWith('.md')) markdown.push(target);
  }
}
walk(root);
for (const file of markdown) {
  const text = readFileSync(file, 'utf8');
  for (const match of text.matchAll(/\[[^\]\n]*\]\((<[^>]+>|[^\s)]+)\)/g)) {
    const destination = match[1].replace(/^<|>$/g, '');
    if (/^[a-z]+:\/\//i.test(destination) || destination.startsWith('#')) continue;
    checkedLinks++;
    if (!path.isAbsolute(destination)) errors.push(`${path.relative(root, file)}: nonabsolute link ${destination}`);
    const line = destination.match(/:(\d+)$/)?.[1];
    const target = destination.replace(/:\d+$/, '').replace(/#.*$/, '');
    if (!existsSync(target)) {
      if (!(writeCoverage && target === coverageTarget)) errors.push(`${path.relative(root, file)}: missing target ${target}`);
      continue;
    }
    if (line && statSync(target).isFile() && Number(line) > readFileSync(target, 'utf8').split('\n').length) errors.push(`${path.relative(root, file)}: line out of range ${destination}`);
  }
}
if (writeCoverage) {
  if (errors.length) throw new Error('Coverage generation blocked:\n' + errors.join('\n'));
  const lines = ['# Command-to-phase coverage', '',
    `All ${auditReports.length} individual audit reports have exactly one primary delivery owner. Policy, command-kernel, client migration, qualification and production gates apply across every row. Aliases remain grouped with their canonical report. This is implementation ownership, not a statement that a feature already exists.`, '',
    '| Audited spellings | Audit report | Primary production phase |',
    '| --- | --- | --- |'];
  for (const file of auditReports) {
    const report = file.slice(0, -3);
    const content = readFileSync(path.join(auditRoot, 'commands', file), 'utf8');
    const commands = content.match(/^Claude commands:\s*(.+)$/m)?.[1] || report;
    const phase = byReport.get(report);
    lines.push(`| ${commands.replaceAll('|', '\\|')} | [${report}](${path.join(auditRoot, 'commands', file)}) | [${phase.slice(0, -3)}](${path.join(root, phase)}) |`);
  }
  lines.push('', '## Existing Jcode registrations to preserve', '',
    `All ${nativeNames.size} captured Jcode registrations have one owner for existing behavior. This table retains audited visibility and names. Registry descriptions can be stale, as the child source traces demonstrate for /btw. The owner must trace actual effects and retain richer behavior, or provide an explicit reversible compatibility disposition. Imported and native meanings can have different domain owners, but they share one reviewed descriptor family and one owner for each effect.`, '',
    '| Existing Jcode spelling | Audited registration | Native preservation phase |',
    '| --- | --- | --- |');
  for (const command of [...nativeRegistry.commands].sort((a, b) => a.name.localeCompare(b.name))) {
    const phase = nativeOwners.get(command.name);
    lines.push(`| \`${command.name}\` | ${command.registration} | [${phase.slice(0, -3)}](${path.join(root, phase)}) |`);
  }
  lines.push('', 'The [captured native registry](' + path.join(auditRoot, 'jcode-evidence/registry.json') + ') and [Jcode capability reverse map](' + path.join(auditRoot, '09-jcode-capabilities-to-reuse.md') + ') are mandatory scope. Supplemental non-registered runtime/host/session/account/loop operations and dynamic contributions also require ownership and acceptance closure before phase09.', '');
  writeFileSync(coverageTarget, lines.join('\n'));
}
console.log(JSON.stringify({phase_files: expectedPhases.length, assigned_audit_reports: byReport.size, actual_audit_reports: auditReports.length, native_registrations: nativeNames.size, assigned_native_registrations: nativeOwners.size, milestones: nodes.size, topological_order: order, markdown_files: markdown.length, checked_local_links: checkedLinks, errors, warnings, scope: 'Document ownership, dependency and link checks only. This does not prove implementation, runtime correctness, external APIs or production readiness.'}, null, 2));
if (errors.length) process.exitCode = 1;
