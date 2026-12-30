import fs from 'node:fs';
import {createHash} from 'node:crypto';
import assert from 'node:assert/strict';

export const hash=b=>createHash('sha256').update(b).digest('hex');
export const reject=(1n<<64n)-1n;
export const pack=(r,f)=>(BigInt(r)<<32n)|BigInt(f);
// Independent, field-at-a-time recognizer. Use Latin-1 to preserve byte offsets.
// Fields are either unquoted or a quoted sequence with doubled quotes.
// The separator token consumes at least one byte except at EOF.
export function reference(bytes,limit=65536){
 const s=bytes.toString('latin1');
 const field=/(?:"(?:[^"]|"")*"|[^",\r\n]*)(,|\r?\n|$)/y;
 let rows=0,fields=0,columns=0;
 if(!s.length)return 0n;
 for(;;){
  const m=field.exec(s);
  if(!m)return reject;
  fields++;if(++columns>limit)return reject;
  if(m[1]===',')continue;
  rows++;columns=0;
  if(field.lastIndex===s.length)return pack(rows,fields);
 }
}
export const corpora=['blood18k','measurements','plain','multiline','wide','no_final_lf','bad_last'];
export const tasks=corpora.map(id=>'strict/'+id);
export function data(id){
 const upstream=()=>fs.readFileSync(new URL('../fixtures/csv_18k.csv',import.meta.url));
 const rows=(n,f)=>Buffer.from(Array.from({length:n},(_,i)=>f(i)).join(''));
 switch(id){
  case 'blood18k':return upstream();
  case 'measurements':return fs.readFileSync(new URL('../fixtures/samples.csv',import.meta.url));
  case 'plain':return rows(31000,i=>i+',a,'+(i%17)+',,station-'+(i%127)+',32,\n');
  case 'multiline':return rows(18000,i=>i+',"Ää,ö'+(i%193)+'","say ""go""\nnext",,"x\ry",'+(i%11)+(i%2?'\r\n':'\n'));
  case 'wide':return rows(1400,i=>i+',"'+('a'.repeat(480+i%211))+'","'+(i%13)+'",\r\n');
  case 'no_final_lf':return upstream().subarray(0,-2);
  case 'bad_last':return Buffer.concat([upstream(),Buffer.from('bad,"open\n')]);
  default:throw Error(id);
 }
}
export function generate(){
 const pins={};
 for(const id of corpora){
  const b=data(id),value=reference(b);
  assert.equal(value===reject,id==='bad_last');
  if(id.startsWith('blood')||id==='no_final_lf')assert.equal(value,pack(18001,90005));
  pins[id]={bytes:b.length,sha256:hash(b),answer:value.toString(),
   rows:value===reject?null:Number(value>>32n),fields:value===reject?null:Number(value&0xffffffffn)};
 }
 return pins;
}
