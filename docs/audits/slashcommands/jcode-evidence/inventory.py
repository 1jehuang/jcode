#!/usr/bin/env python3
"""Read-only source inventory. Run from repository root. Outputs Markdown or JSON."""
import collections, json, pathlib, re, subprocess, sys
root = pathlib.Path(__file__).resolve().parents[4]
registry = root / 'crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs'
text = registry.read_text().split('/// Every non-hidden')[0]
pattern = r'RegisteredCommand::(public|remote|hidden)\(\s*"([^"]+)"\s*,\s*("(?:[^"\\]|\\.)*"|crate::tui::keybind::EFFORT_HELP)\s*,?\s*\)'
rows = []
files = sorted((root / 'crates/jcode-tui/src/tui/app').glob('*.rs'))
files += sorted((root / 'crates/jcode-tui/src/tui/app/remote').glob('*.rs'))
files = [p for p in files if 'test' not in p.name and p != registry and p.name not in ['commands_dispatch.rs'] and 'preview' not in p.name]
for m in re.finditer(pattern, text):
    kind, name, desc = m.groups()
    desc = json.loads(desc) if desc.startswith('"') else 'Show or set provider-supported reasoning effort'
    line = text[:m.start()].count('\n') + 1
    hits = []
    for p in files:
        for n, source in enumerate(p.read_text().splitlines(), 1):
            if ('"' + name + '"') in source or ('"' + name + ' ') in source:
                if source.lstrip().startswith(('//', 'assert', '(', '"')): continue
                hits.append((str(p.relative_to(root)), n))
                break
    rows.append(dict(name=name, registration=kind, behavior=desc, registry_line=line, source_hits=hits))
if '--json' in sys.argv:
    observed_commit = subprocess.check_output(['git', '-C', str(root), 'rev-parse', 'HEAD'], text=True).strip()
    print(json.dumps({'commit':observed_commit,'counts':dict(collections.Counter(r['registration'] for r in rows)), 'total':len(rows),'commands':rows}, indent=2))
else:
    print('| Name | Visibility | Registered behavior | Handler evidence |')
    print('| --- | --- | --- | --- |')
    base = str(root) + '/'
    for r in rows:
        sources = r['source_hits'][:2]
        links = ', '.join(f'[{p.split("/")[-1]}:{n}]({base}{p}:{n})' for p,n in sources)
        reg = f'[{r["registration"]}]({base}crates/jcode-tui/src/tui/app/state_ui_input_helpers.rs:{r["registry_line"]})'
        behavior = r['behavior'].replace('|', '\\|')
        print(f'| `{r["name"]}` | {reg} | {behavior} | {links or "Connected-client route, see route matrix"} |')
