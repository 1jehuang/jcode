import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const auditRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const repoRoot = path.resolve(auditRoot, '../../..');
const readJson = relative => JSON.parse(readFileSync(path.join(auditRoot, relative), 'utf8'));
const publicCatalog = readJson('evidence/claude-public-catalog.json');
const jcode = readJson('jcode-evidence/registry.json');
const installedRegistry = readJson('claude-artifact-evidence/registry-members.json');
const bundledFactories = readJson('claude-artifact-evidence/bundled-skills.json');
const commandRoot = path.join(auditRoot, 'commands');
const commandFiles = readdirSync(commandRoot).filter(name => name.endsWith('.md')).sort();
const allMarkdown = [];
function walk(directory) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const target = path.join(directory, entry.name);
    if (entry.isDirectory()) walk(target);
    else if (entry.name.endsWith('.md')) allMarkdown.push(target);
  }
}
walk(auditRoot);

const errors = [];
const warnings = [];
let localLinks = 0;
for (const file of allMarkdown) {
  const text = readFileSync(file, 'utf8');
  for (const match of text.matchAll(/\[[^\]\n]*\]\((<[^>]+>|[^\s)]+)\)/g)) {
    let destination = match[1].replace(/^<|>$/g, '');
    if (/^[a-z]+:\/\//i.test(destination) || destination.startsWith('#') || destination.startsWith('mailto:')) continue;
    localLinks++;
    const lineMatch = destination.match(/:(\d+)(?:#.*)?$/) || destination.match(/#L(\d+)$/);
    const line = lineMatch ? Number(lineMatch[1]) : null;
    destination = destination.replace(/:(\d+)(?:#.*)?$/, '').replace(/#.*$/, '');
    const resolved = path.resolve(path.dirname(file), decodeURI(destination));
    const label = path.relative(auditRoot, file);
    if (!path.isAbsolute(destination)) errors.push(`${label}: local destination must be absolute: ${match[1]}`);
    if (!existsSync(resolved)) errors.push(`${label}: missing target ${resolved}`);
    else if (line !== null && statSync(resolved).isFile()) {
      const count = readFileSync(resolved, 'utf8').split('\n').length;
      if (line < 1 || line > count) errors.push(`${label}: line ${line} outside ${resolved} (${count} lines)`);
    }
    if (/#L\d+$/.test(match[1])) errors.push(`${label}: use :line for local source links: ${match[1]}`);
  }
  if (text.includes('\u2014')) warnings.push(`${path.relative(auditRoot, file)}: contains an em dash`);
}

const records = commandFiles.map(name => {
  const text = readFileSync(path.join(commandRoot, name), 'utf8');
  const commandLine = text.match(/^Claude commands:\s*(.+)$/m);
  const names = commandLine ? [...commandLine[1].matchAll(/\/[a-zA-Z0-9:_?-]+/g)].map(match => match[0]) : [];
  const concept = text.match(/^Parity:\s*concept\b/m);
  if (concept && names.includes('/history')) warnings.push(`commands/${name}: /history is a comparison concept, not an established current Claude built-in`);
  const parity = text.match(/^Parity:\s*(.+)$/m)?.[1]?.trim();
  if (!names.length) errors.push(`commands/${name}: missing Claude commands metadata`);
  if (!parity) errors.push(`commands/${name}: missing Parity metadata`);
  return { file: path.join(commandRoot, name), names, parity: parity || 'unclassified' };
});
const byCommand = new Map();
for (const record of records) for (const name of record.names) {
  const owners = byCommand.get(name) || [];
  owners.push(record);
  byCommand.set(name, owners);
}
const publicNames = [...new Set(publicCatalog.commands.flatMap(command => command.names))].sort();
const missing = publicNames.filter(name => !byCommand.has(name));
for (const name of missing) errors.push(`No individual comparison covers public catalog entry ${name}`);
const installedNames = [...new Set(installedRegistry.rows.flatMap(command => [command.name, ...(command.aliases || [])]).map(name => '/' + name))].sort();
const bundledNames = [...new Set(bundledFactories.rows.flatMap(command => {
  const name = command.resolvedName || command.name;
  return name && !name.startsWith('name:') ? ['/' + name] : [];
}))].sort();
for (const name of installedNames) if (!byCommand.has(name)) errors.push(`No individual comparison covers installed registry spelling ${name}`);
for (const name of bundledNames) if (!byCommand.has(name)) errors.push(`No individual comparison covers bundled factory name ${name}`);
for (const [name, owners] of byCommand) {
  if (owners.length > 1) warnings.push(`${name}: covered by ${owners.map(record => path.basename(record.file)).join(', ')}`);
}
const jcodeNames = new Set(jcode.commands.map(command => command.name));
const sharedSpelling = publicNames.filter(name => jcodeNames.has(name));
const summary = {
  source_commit: jcode.commit,
  public_catalog_rows: publicCatalog.row_count,
  public_catalog_names: publicNames.length,
  individual_comparison_files: commandFiles.length,
  covered_public_names: publicNames.length - missing.length,
  installed_registry_spellings: installedNames.length,
  covered_installed_registry_spellings: installedNames.filter(name => byCommand.has(name)).length,
  resolved_bundled_factory_names: bundledNames.length,
  covered_bundled_factory_names: bundledNames.filter(name => byCommand.has(name)).length,
  jcode_registered_spellings: jcode.commands.length,
  shared_catalog_registry_spellings: sharedSpelling.length,
  checked_markdown_files: allMarkdown.length,
  checked_local_links: localLinks,
  errors,
  warnings,
  scope: 'Checks document coverage, metadata, and existing local link destinations/line ranges. Shared spelling is not behavior equivalence. No external URL validation, handler execution or runtime parity is established.',
};

if (process.argv.includes('--write-matrix')) {
  if (errors.some(error => !error.endsWith('missing target ' + path.join(auditRoot, '07-coverage-matrix.md')))) throw new Error('Refusing to write the coverage matrix with validation errors:\n' + errors.join('\n'));
  const link = (label, target) => `[${label}](${target})`;
  const lines = [
    '# Coverage matrix and evidence limits',
    '',
    `The captured public reference has ${publicCatalog.row_count} rows and ${publicNames.length} distinct leading names. This includes alias rows and entries explicitly marked removed, including /vim, /pr-comments and /ultraplan. Jcode has ${jcode.commands.length} registered spellings at source commit \`${jcode.commit}\`. Aliases count as spellings. Neither count is a live account-specific command count.`,
    '',
    `There are ${sharedSpelling.length} exact shared spellings between these two inventories. An identical name does not establish matching behavior. The table links each documented Claude name to its individual comparison and records only whether the Jcode completion registry contains that spelling. Unregistered callable Jcode aliases, dynamic skills, cloud gates and host-owned ACP commands require the inventories and reports.`,
    '',
    `The ${commandFiles.length} individual comparison files cover all ${publicNames.length} public catalog names. Extra aliases, removed concepts and artifact-only candidates appear in those files and the installed inventory. Read ${link('Claude artifact evidence', path.join(auditRoot, '01-claude-code-inventory.md'))}, ${link('Jcode route evidence', path.join(auditRoot, '02-jcode-inventory.md'))}, and ${link('cross-client behavior', path.join(auditRoot, '06-resolution-and-client-behavior.md'))} before interpreting a proposed alias.`,
    '',
    `Individual metadata also covers all ${installedNames.length} spellings in the extracted installed built-in union, including aliases, and ${bundledNames.length} literal or resolved bundled-factory names. These are static unions and candidate registrations. Several are hidden, disabled, compatibility stubs or not user-invocable. Unresolved symbolic factories and reserved-name tables remain explicit investigation gaps in the installed inventory.`,
    '',
    '| Claude catalog name | Same spelling in Jcode registry | Parity classification | Individual comparison |',
    '| --- | --- | --- | --- |',
  ];
  for (const name of publicNames) {
    const owners = byCommand.get(name);
    lines.push(`| \`${name}\` | ${jcodeNames.has(name) ? 'Yes' : 'No'} | ${[...new Set(owners.map(record => record.parity))].join(', ').replaceAll('|', '/')} | ${owners.map(record => link(path.basename(record.file, '.md'), record.file)).join(', ')} |`);
  }
  lines.push('', '## Additional installed spellings and comparison concepts', '',
    'These spellings are outside the leading-name set of the captured public table. Read each report for its registration, alias, removed, disabled or model-only status. Metadata coverage does not make an internal command user-invocable.', '',
    '| Additional spelling | Parity classification | Individual comparison |',
    '| --- | --- | --- |');
  for (const name of [...byCommand.keys()].filter(name => !publicNames.includes(name)).sort()) {
    const owners = byCommand.get(name);
    lines.push(`| \`${name}\` | ${[...new Set(owners.map(record => record.parity))].join(', ').replaceAll('|', '/')} | ${owners.map(record => link(path.basename(record.file, '.md'), record.file)).join(', ')} |`);
  }
  lines.push('', '## Reproduction and limits', '',
    `Run \`node docs/audits/slashcommands/evidence/validate-audit.mjs\` from ${repoRoot} to check coverage and local links. Add \`--write-matrix\` to regenerate this table after validating all files. The validator checks source line ranges, not the semantic correctness of a citation. The public catalog collector records retrieval time, document digest and table forms. It does not prove installed membership or availability.`, '',
    'Public documentation, static shipped code, source tests, and harmless runtime identity captures answer different questions. The audit does not report proposed acceptance scenarios as passed tests. Account-gated cloud launches, consent dialogs, external publishing, account mutation, arbitrary MCP side effects, and live model behavior remain unexercised.', '',
    'A missing built-in means the bounded registry and dispatch searches did not establish that command contract. Installed user skills may use the same name. Per-command reports identify reusable Jcode capabilities even when the direct spelling is absent.', '');
  writeFileSync(path.join(auditRoot, '07-coverage-matrix.md'), lines.join('\n'));
}
console.log(JSON.stringify(summary, null, 2));
if (errors.length) process.exitCode = 1;
