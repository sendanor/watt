// Single timing loop shared by V8 and JavaScriptCore. Read inputs once per task.
(function () {
'use strict'
const bun = typeof Bun !== 'undefined'
const bytes = f=>require('node:fs').readFileSync(f)
const text = f=>bytes(f).toString('utf8')
const args=process.argv.slice(2)
const report=console.log
const group='release', s=Number(args[0]), preflight=args[1]==='check'
const prefix = 'watt-benchmarks/', fx=prefix+'fixtures/'

const U=n=>BigInt.asUintN(64,n)
const need=(v,msg)=>{if(!v)throw Error(msg)}
const cases = text(fx+'expected.tsv').trim().split('\n').slice(1).map(l=>l.split(/\s+/))
const tasks = cases.filter(x=>x[0]===args[1]).map(([name,answer,size])=>({name,answer,size:+size}))
need(tasks.length===1&&Number.isInteger(s)&&s>=0&&s<3,'arguments')
const spec=require('./manifest.json').workloads['upstream.'+args[1]]
const seed = 0x19a8c231
const runtime=bun?'Bun':'Node', version=bun?Bun.version:process.version
need(bun?version==='1.4.4':version==='v26.14.0','Unexpected runtime '+version)
const row={group,session:s,engine:bun?'JSC':'V8',runtime,version,revision:bun?Bun.revision:process.versions.v8,tasks:{}}
for(let j=0;j<tasks.length;j++) {
 const task=tasks[(j+2*s)%tasks.length],{name,size}=task
 const key='release/'+name
 const data=bytes(fx+spec.input)
 need(data.length===size,key+' length')
 const src=JSON.parse(args[2])
 const reverse=JSON.parse(args[3])
 const cold=[]
 const entries=src.map((file,i)=>{
   const binary=bytes(file); const begin=performance.now(); const m=new WebAssembly.Module(binary)
   need(WebAssembly.Module.imports(m).length===0,file+' imports')
   const e=new WebAssembly.Instance(m).exports
   const startMs=performance.now()-begin; const p=file.endsWith('official.wasm') ? e.blood_alloc(size,16)>>>0 : e.bench_alloc ? e.bench_alloc(size)>>>0 : 1048576
   need(p>0&&p+size<=e.memory.buffer.byteLength,'memory '+file)
   new Uint8Array(e.memory.buffer,p,size).set(data)
   const fn=!e.bench_alloc&&!e.blood_alloc?e.bench:e['b_bench_'+name.replace('_4mb','')]
   need(fn.length===4,file+' signature')
   return {fn,p,e,startMs}
 })
 const value=BigInt(task.answer)
 function reference(k) {
   let x=0n
   for(let i=0;i<k;i++) x=U((x*1099511628211n)^value^BigInt(i^seed))
   return x
 }
 const samples=[]
 function batch(arm,k,phase,index) {
   need(k>0&&k<=65536,'invalid repetition count')
   const {fn,p}=entries[arm]
   const start=performance.now()
   const v=fn(p,size,seed,k)
   const ms=performance.now()-start
   need(U(v)===reference(k),key+' fold '+arm+' '+k+' '+U(v)+' '+reference(k))
   samples.push({arm,phase,index,k,ms})
   return ms
 }
 for(const arm of entries.keys()){
    const {fn,p}=entries[arm]
    const t0=performance.now();const direct=U(fn(p,size,0,1));cold.push({firstMs:performance.now()-t0,initMs:entries[arm].startMs})
    need(direct===value,key+' '+src[arm]+' got '+direct+' wanted '+value)
    batch(arm,2,'check',0)
 }
 if(preflight){report(key+' verified '+value);continue}
 const order=r=>{
 const a=src.map((_,i)=>(i+Math.floor(r/2)+s)%src.length)
 return (r%2===0)!==reverse?a:a.reverse()
 }
 const k=spec.passes
 for(let r=0;r<6;r++)for(const arm of order(r))batch(arm,k,'warmup',r)
 for(let r=0;r<24;r++)for(const arm of order(r))batch(arm,k,'measure',r)
 for(let r=0;r<3;r++)for(const arm of order(r))for(const m of r===1?[10,1]:[1,10])batch(arm,k*m,'scale',r)
 for(const {e,p} of entries){
    const b=new Uint8Array(e.memory.buffer,p,size)
    for(let i=0;i<size;i++)need(b[i]===data[i],key+' input changed')
    if(e.bench_free)e.bench_free(p,size)
    else if(e.blood_free)e.blood_free(p,size)
 }
 row.tasks[key]={...task,src,k,seed,cold,samples}
}
if(!preflight)report(JSON.stringify(row))
})()
