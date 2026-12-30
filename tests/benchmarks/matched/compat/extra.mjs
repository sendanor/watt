// Additional untimed inputs. The explore/ groups deliberately leave the benchmark domain.
import {readFileSync as read} from 'node:fs'
import assert from 'node:assert/strict'
const lengths = [...Array.from({length:96},(_,i)=>i), ...[128,256,512,1024,4096,65536].flatMap(n=>[n-1,n,n+1])]
function *permutations(xs){
 if(!xs.length) yield []
 else for(const x of xs)for(const rest of permutations(xs.filter(a=>a!==x)))yield [x,...rest]
}
export function *jsonExtra(){
 const src=read('watt-benchmarks/fixtures/ndjson_64k.ndjson','utf8')
 const rows=src.trimEnd().split('\n')
 assert.equal(rows.length,64000)
 const moved=rows.map(s=>{
  const {id,ts,level,msg,lat}=JSON.parse(s)
  assert.equal(JSON.stringify({id,ts,level,msg,lat}),s)
  return JSON.stringify({ts,level,msg,id,lat})+'\n'
 }).join('')
 assert.equal(Buffer.byteLength(src),Buffer.byteLength(moved))
 yield ['structured/reordered','id-after-message',moved]
 const rec={id:19,ts:1234,level:'info',msg:'GET /x',lat:32}
 const raw=JSON.stringify(rec)
 const msg=s=>raw.replace('"GET /x"',()=>'"'+s+'"')
 const other=s=>'{"other":'+s+','+raw.slice(1)
 for(const p of permutations(Object.keys(rec))){
  const s=JSON.stringify(Object.fromEntries(p.map(k=>[k,rec[k]])))
  yield ['structured/order',p.join('-'),s+'\n'+raw+'\r\n'+s]
 }
 for(const n of lengths){
  const prefix='x'.repeat(n)
  const value=prefix+'🎲é中文\\u2603\\r\\n\\t\\"\\/\\\\'
  yield ['structured/messages','first-'+n,msg(value)]
  yield ['structured/messages','last-'+n,msg(value).replace('"id":19,','').replace('}',',"id":19}')]
  yield ['structured/mixed','records-'+n,rows.slice(0,8).map((s,j)=>j===4?msg(value):s).join('\n')+'\n']
 }
 for(const p of Object.keys(rec)){
  const name=JSON.stringify(p)
  yield ['structured/escaped-keys',p,raw.replace(name,'"\\u00'+p.charCodeAt(0).toString(16)+p.slice(1)+'"')]
  yield ['explore/members','missing-'+p,JSON.stringify({...rec,[p]:undefined})]
  yield ['explore/members','duplicate-'+p,raw.slice(0,-1)+','+name+':'+JSON.stringify(rec[p])+'}']
 }
 for(const field of ['id','lat','ts']){
  for(const s of ['0','1','4294967296','9007199254740991','18446744073709551615','18446744073709551616','-1','-0','1e2','1.25','01','0x12','0E+00','"1"','false','[]','null'])
   yield ['explore/numbers',field+'-'+s,raw.replace('"'+field+'":'+rec[field],'"'+field+'":'+s)]
 }
 for(const [j,gap] of ['',' ','\t','\r','\r\n\n','\b',',',';','null','[',']','\0','\ufeff'].entries())
  yield ['explore/stream',j,raw+gap+raw]
 for(const depth of [1,2,63,64,126,127,128,129]){
  yield ['explore/unknown','array-'+depth,other('['.repeat(depth)+'true'+']'.repeat(depth))]
  yield ['explore/unknown','object-'+depth,other('{"x":'.repeat(depth)+'0'+'}'.repeat(depth))]
 }
 for(const s of ['true','null','-4.9e-10','18446744073709551616','{}','[]','false','"{}"','"\\ud801"', '1e9999','01','1e','[],"other":"a"'])
  yield ['explore/unknown','value-'+s,other(s)]
 for(let n=0;n<raw.length;n++)yield ['explore/truncated',n,raw.slice(0,n)]
 const codes=['','\\ud800','\\udfff','\\udc00','\\u1234','\\uDADA','\\ufffd','\\','\\u00','\\uGGGG','x','👩']
 for(const [a,x] of codes.entries())for(const [b,y] of codes.entries())
  yield ['explore/escapes',a+'-'+b,msg(x+y)]
 for(let n=0;n<=255;n++){
  const b=Buffer.from(msg('~'))
  b[b.indexOf('~')]=n
  yield ['explore/bytes',n,b]
 }
}
export function *csvExtra(){
 for(const n of lengths){
  const prefix='x'.repeat(n)
  const rows=['1,"'+prefix+'","b","a""b",42','2,"a","'+prefix+'\r\nb","",0',
   '3,"e,4",'+prefix+',,"hi"','4,"""'+prefix+'","a",b,0', '5,🙂,"é","'+prefix+'""",2']
  for(const [j,sep] of ['\n','\r\n'].entries()){
   yield ['structured/five-columns',n+'-'+j,rows.join(sep)+sep]
   yield ['structured/final-line',n+'-'+j,rows.join(sep)]
  }
  for(const [j,end] of ['"a"b', '"""','x,y"\n','"\r\n','"\n"', '""x"",,', '"a""b""', '"a"\r\n,\r', '\r\r\n', '\r\n\n,','",",\r', 'a,"b" "c",'].entries())
   yield ['explore/csv-punctuation',n+'-'+j,prefix+','+end]
 }
 for(const n of [65533,65534,65535,65536,65537]){
  for(const [j,sep] of ['\r\n','\r','\n',''].entries())
   yield ['explore/width',n+'-'+j,'q\n'+','.repeat(n)+'"zz"'+sep]
 }
 for(const [j,row] of ['a,"b",c,d,"e""f"\r\n','a,b,c,"é,ð",☀\n','1,2,3,4,5\n','\r\n','\n','""\n',',,\r\n'].entries()){
  for(const n of [1,2,3,7,17,127,1023])
   yield ['explore/row-count',j+'-'+n,row.repeat(n)]
 }
 let state=0x61358b
 const next=()=>state=(Math.imul(state,1664525)+1013904223)>>>0
 const alphabet=[97,98,99,0,255,194,163,32,34,34,44,44,44,13,10,9]
 for(let i=0;i<4096;i++){
  const b=Buffer.alloc(next()>>>22)
  for(let j=0;j<b.length;j++)b[j]=alphabet[next()>>>28]
  yield ['explore/byte-stream',i,b]
 }
}
