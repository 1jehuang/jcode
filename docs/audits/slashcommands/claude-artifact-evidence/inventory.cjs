const fs=require('node:fs'),crypto=require('node:crypto');
const parser=require(process.env.REA_AUDIT_BABEL_PARSER || '@babel/parser');
const file=process.argv[2],s=fs.readFileSync(file,'utf8');
const ast=parser.parse(s,{sourceType:'module',plugins:['importAttributes']});
const bindings=new Map(),functions=new Map(),objects=[];
function walk(n){if(!n||typeof n!=='object')return;if(n.type==='VariableDeclarator'&&n.id.type==='Identifier')bindings.set(n.id.name,n.init);if(n.type==='FunctionDeclaration'&&n.id)functions.set(n.id.name,n);if(n.type==='ObjectExpression'&&n.properties.some(p=>p.key?.name==='type'&&['local','local-jsx','prompt'].includes(p.value?.value)))objects.push(n);for(const [k,v]of Object.entries(n)){if(['loc','start','end','extra'].includes(k))continue;if(Array.isArray(v))v.forEach(walk);else if(v&&typeof v==='object')walk(v)}}walk(ast);
function resolve(n,seen=new Set()){if(n?.type==='Identifier'&&!seen.has(n.name)){seen.add(n.name);return resolve(bindings.get(n.name),seen)}return n}
function text(n){return n?s.slice(n.start,n.end):null}
const rows=objects.map(o=>{const props=Object.fromEntries(o.properties.filter(p=>p.key).map(p=>[p.key.name??p.key.value,p]));const names=[...bindings].filter(([k,v])=>resolve(v)===o).map(([k])=>k);return{names,offset:o.start,type:props.type?.value?.value,name:props.name?.value?.value??text(props.name),aliases:text(props.aliases?.value),description:text(props.description?.value??props.description),flags:Object.fromEntries(['isEnabled','isHidden','supportsNonInteractive','userFacingName','source','disableModelInvocation','disableBridgeInvocation','requires','thinClientDispatch','immediate','load'].filter(k=>props[k]).map(k=>[k,text(props[k])])),declaration:text(o)}});
const registries=Object.fromEntries(['dfl','YEd','Ego','Ine','V3','Gce','uXs','hcn','X2t','LIi'].map(k=>[k,text(functions.get(k))]));
console.log(JSON.stringify({file,sourceSha256:crypto.createHash('sha256').update(s).digest('hex'),objectCount:rows.length,rows,registries},null,2));
