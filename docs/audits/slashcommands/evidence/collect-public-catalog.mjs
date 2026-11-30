import { createHash } from 'node:crypto';
import { writeFileSync } from 'node:fs';

// Capture inventory metadata, not a copy of the vendor documentation.
// A documentation row is not proof that an installed runtime enables a command.
const url = 'https://code.claude.com/docs/en/commands.md';
const response = await fetch(url);
if (!response.ok) throw new Error(`HTTP ${response.status} from ${url}`);
const text = await response.text();
const commands = text.split('\n').flatMap((line, index) => {
  if (!/^\| `\//.test(line)) return [];
  const firstCell = line.split(' | ')[0];
  const forms = [...firstCell.matchAll(/`(\/[^`]+)`/g)].map(match => match[1]);
  const aliases = [...line.matchAll(/Alias(?:es)?:\s*((?:`\/[^`]+`[ ,]*(?:and )?)+)/g)]
    .flatMap(match => [...match[1].matchAll(/`(\/[^`]+)`/g)].map(alias => alias[1]));
  const kind = line.includes('**[Workflow]') ? 'workflow' : line.includes('**[Skill]') ? 'skill' : 'command';
  return [{ source_line: index + 1, names: [...new Set(forms.map(form => form.split(/[\s[]/)[0]))], forms, aliases, kind }];
});
if (commands.length < 50) throw new Error('Unexpected catalog shape; inspect the document before updating the audit');
const result = {
  source_url: url,
  retrieved_at: new Date().toISOString(),
  source_sha256: createHash('sha256').update(text).digest('hex'),
  source_bytes: Buffer.byteLength(text),
  row_count: commands.length,
  canonical_name_count: new Set(commands.flatMap(command => command.names)).size,
  scope: 'Rows in the public All commands table. Aliases elsewhere, hidden commands, installed registry membership and per-account enablement require separate evidence.',
  commands,
};
const json = JSON.stringify(result, null, 2) + '\n';
if (process.argv[2]) writeFileSync(process.argv[2], json);
else process.stdout.write(json);
