const fs=require('node:fs');
const b=fs.readFileSync(process.argv[2]||'/Users/siavash/.local/share/claude/versions/2.1.332');
const terms=['function Us(n,r){let e=r.find','function nl(e){if(!vzi','function Tie(e){if(or()','function dfl(){','getPromptForCommand','case"local-jsx":'];
const out=[];
for(const term of terms){let at=-1,count=0;while((at=b.indexOf(term,at+1))>=0){if(++count>30)break;out.push({term,fileOffset:at,text:b.subarray(Math.max(0,at-100),at+2600).toString().split('\0')[0]});}}
fs.writeFileSync(process.argv[3],JSON.stringify(out,null,2)+'\n');
