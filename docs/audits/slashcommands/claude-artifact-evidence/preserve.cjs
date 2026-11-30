const fs=require('node:fs');
const root=__dirname,a=JSON.parse(fs.readFileSync(process.argv[2])),m=JSON.parse(fs.readFileSync(process.argv[3]));
fs.writeFileSync(root+'/command-objects.json',JSON.stringify({binarySha256:a.binarySha256,chunkCount:a.chunkCount,sourceBytes:a.sourceBytes,parseErrors:a.errors,rows:a.rows},null,2)+'\n');
fs.writeFileSync(root+'/registry.json',JSON.stringify({sourceSha256:m.sourceSha256,registries:m.registries},null,2)+'\n');
const b=fs.readFileSync('/Users/siavash/.local/share/claude/versions/2.1.332');
const selections=[['command-lookup','function Us(n,r){let e=r.find',1300],['enabled-policy','function nl(e){if(!vzi',850],['availability','function Tie(e){if(or()',900],['menu-filter','function gCr(e){if(e.userInvocable',300],['requirement-defaults','function URs(e)',1400],['constructor-and-stubs','function Oro(',1700],['upsells','var jmo=',1500],['build-null-gates','var fYe=null',1700],['bundled-wrapper','function Ac(e){let{skillRoot',3400]];
const out=selections.map(([id,term,length])=>{let at=b.indexOf(term);return{id,fileOffset:at,text:at<0?null:b.subarray(at,at+length).toString().split('\0')[0]}});
fs.writeFileSync(root+'/focused-excerpts.json',JSON.stringify(out,null,2)+'\n');
fs.writeFileSync(root+'/dispatch.txt',b.subarray(345755700,345766000));
