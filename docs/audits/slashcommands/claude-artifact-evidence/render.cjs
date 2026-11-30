const fs=require('fs');
const root=__dirname,rows=JSON.parse(fs.readFileSync(root+'/registry-members.json')).rows;
const groups=new Map;for(const r of rows){let a=groups.get(r.name)??[];a.push(r);groups.set(r.name,a)}
const table=['| Canonical spelling | Types | Aliases |','| --- | --- | --- |',...[...groups].sort(([a],[b])=>a.localeCompare(b)).map(([name,rs])=>`| \`${name}\` | ${[...new Set(rs.map(r=>r.type))].join(', ')} | ${[...new Set(rs.flatMap(r=>r.aliases))].map(n=>'`'+n+'`').join(', ')||'None'} |`)].join('\n');
let doc=fs.readFileSync(root+'/../01-claude-code-inventory.md','utf8');doc=doc.replace('<!-- INVENTORY_TABLE -->',table);fs.writeFileSync(root+'/../01-claude-code-inventory.md',doc);
const b=fs.readFileSync('/Users/siavash/.local/share/claude/versions/2.1.332'),skills=JSON.parse(fs.readFileSync(process.argv[2]));
const map={YA:'artifact-capabilities','$q':'artifact-design',Ayn:'artifact-diagramming',px:'code-review',EHo:'commit','$Mr':'cowork-plugin',LMr:'dataviz',fTe:'design',NMr:'design-sync',LUl:'explain-usage',vHo:'pr',Ryn:'simplify',BUe:'verify',Hpt:'schedule',gmn:'send-to-project',Uq:'workflow-authoring',NUl:'setup-claude',UIe:'loop'};
for(const r of skills){let id=r.name.startsWith('name:')?r.name.slice(5):null;if(map[id]){r.resolvedName=map[id];let needle=Buffer.from(id+'="'+map[id]+'"'),p=b.indexOf(needle);r.nameLiteralEvidence={fileOffset:p,text:needle.toString()}}}
fs.writeFileSync(root+'/bundled-skills.json',JSON.stringify({method:'Exact bundled-factory import and inert call AST. resolvedName uses explicit shipped symbol literals; module reachability remains unproven.',rows:skills},null,2)+'\n');
