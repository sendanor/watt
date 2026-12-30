// Untimed differential checks for the exact four-argument benchmark exports.
// Usage from workloads: node matched/compat/combined-check.mjs [csv_parse csv_count json_ndjson]
// The original Blood binary is the oracle for compatibility. The strict cases
// supply input bytes only. They were written for a different CSV/JSON dialect.
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {readFileSync as read} from 'node:fs'
import {fileURLToPath} from 'node:url'
import {corpora,data} from '../../watt-benchmarks/fair/data.mjs'
import {csvExtra,jsonExtra} from './extra.mjs'

process.chdir(fileURLToPath(new URL('../../',import.meta.url)))
const digest = x=>createHash('sha256').update(x).digest('hex')
const upstream='watt-benchmarks/'
const official=upstream+'blood/official.wasm'
const manifest=JSON.parse(read('manifest.json'))
const combined='combined-off.wasm'
assert.equal(digest(read(official)),manifest.published_modules.blood)
assert.equal(digest(read(combined)),manifest.published_modules['combined-off'])
const specs={}
for(const row of read(upstream+'fixtures/expected.tsv','utf8').trim().split('\n').slice(1)){
 const [name,value]=row.split(/\s+/)
 if(['csv_parse','csv_count','json_ndjson'].includes(name))
   specs[name]=[manifest.workloads['upstream.'+name].input,BigInt(value)]
}
const fixturePins=manifest.files
const masks=JSON.parse(read(upstream+'fair/expected.json','utf8'))
const args=process.argv.slice(2)
const tasks=args.length?args:Object.keys(specs)
for(const name of tasks)assert(Object.hasOwn(specs,name),'unsupported task: '+name)
assert.equal(tasks.length,new Set(tasks).size)
const rejected=0xdeadbeefdeadbeefn
const unsigned=n=>BigInt.asUintN(64,n)
const seeds=[[0,1],[0x19a8c231,3],[0xfedcba98,2]]
function fold(one,seed,passes){
 let v=0n
 for(let i=0;i<passes;i++)v=unsigned(v*1099511628211n ^ BigInt(seed) ^ BigInt(i) ^ one)
 return v
}
function moduleFor(file){
 const blob=read(file), m=new WebAssembly.Module(blob)
 assert.deepEqual(WebAssembly.Module.imports(m),[])
 assert.equal(WebAssembly.Module.customSections(m,'name').length,0)
 const e=new WebAssembly.Instance(m,{}).exports
 assert(e.memory instanceof WebAssembly.Memory)
 const isBlood=file===official
 const allocate=isBlood? n=>e.blood_alloc(n,16):n=>e.bench_alloc(n)
 const release=isBlood? e.blood_free:e.bench_free
 assert.equal(typeof release,'function')
 for(const task of Object.keys(specs))assert.equal(e['b_bench_'+task].length,4,file+' '+task+' entry point')
 const sha256=digest(blob)
 return task=>{
  const fn='b_bench_'+task
  return {
   file,export:fn,sha256,allocator:isBlood?'blood_alloc(len, 16)':'bench_alloc(len)',
   invoke(input){
    const len=input.length,p=allocate(len)
    assert(Number.isInteger(p)&&p>0&&p+len<=e.memory.buffer.byteLength,file+' capacity')
    try{
     new Uint8Array(e.memory.buffer,p,len).set(input)
     let unchanged=true
     const answers=seeds.map(([seed,passes])=>{
      try{return unsigned(e[fn](p,len,seed,passes))}
      catch(error){return 'trap: '+error.message}
      finally{if(!Buffer.from(e.memory.buffer,p,len).equals(input))unchanged=false}
     })
     return {answers,unchanged}
    }finally{release(p,len)}
   }
  }
 }
}
const bloodModule=moduleFor(official)
const wattModule=moduleFor(combined)
function* baseCases(task){
 const json=task==='json_ndjson'
 const body=read(upstream+'cases/'+(json?'values':'csv')+'.jsonl')
 assert.equal(digest(body),json?'30b82596dc3a8c8ed15efccf2ea749eaf27a9719418d6429b7c1e247eef24d1c':'6bdbb25a68522177ab7806413a71273ff0b0e972ea89e4ce5dae58f19a5d7b06')
 for(const line of body.toString().trimEnd().split('\n')){
  const t=JSON.parse(line)
  if(json && t.task!==task)continue
  yield ['controls',t.id,Buffer.from(t.hex,'hex')]
 }
 if(!json)for(const id of corpora){
  let b
  process.chdir(upstream)
  try{b=data(id)}finally{process.chdir('..')}
  assert.equal(digest(b),masks[id].sha256)
  yield [id==='blood18k'?'fixture':'controls',id,b]
 }
 if(json)yield ['fixture','ndjson_64k',read(upstream+'fixtures/ndjson_64k.ndjson')]
}
function compare(task){
 const [fixture,expected]=specs[task],json=task==='json_ndjson'
 const ref=bloodModule(task)
 const w=wattModule(task)
 const streams=seeds.map(()=>[createHash('sha256'),createHash('sha256')])
 const seen=new Set(),ids=new Set()
 const totals={},mismatches=[],fixtures=[]
 function check(group,id,bytes){
  const b=Buffer.from(bytes),key=group+'/'+id,hash=digest(b)
  assert(!ids.has(key),key)
  ids.add(key)
  seen.add(hash)
  const rec=totals[group]??={cases:0,referenceRejected:0,referenceTrap:0,disagreements:0}
  rec.cases++
  const blood=ref.invoke(b),watt=w.invoke(b)
  const one=blood.answers[0]
  if(one===rejected)rec.referenceRejected++
  if(typeof one!=='bigint')rec.referenceTrap++
  const differences=[]
  for(const [j,[seed,k]] of seeds.entries()){
   const known=typeof one==='bigint'?fold(one,seed,k):null
   if(known===null||blood.answers[j]!==known||watt.answers[j]!==known)differences.push(j)
   for(const [index,result] of [blood,watt].entries())
    streams[j][index].update(key+' '+hash+' '+String(result.answers[j])+'\n')
  }
  if(group==='fixture'||group==='structured/reordered'){
   if(group==='fixture'){
    assert.equal(hash,fixturePins[fixture])
    assert.equal(one,expected,task+' published checksum')
   }else{
    assert.equal(hash,'818a52ab260afe1514058733cb00f9dd79da30031effffab788a3e91a87b6df2')
    assert.equal(one,expected,task+' reordered checksum')
   }
   fixtures.push({id,sha256:hash,bytes:b.length,Blood:blood.answers,WATT:watt.answers})
  }
  if(differences.length||!blood.unchanged||!watt.unchanged){
   rec.disagreements++
   mismatches.push({group,id,bytes:b.length,sha256:hash,
    firstBytesHex:b.subarray(0,128).toString('hex'),differences,Blood:blood,WATT:watt})
  }
 }
 for(const args of baseCases(task))check(...args)
 assert.equal(totals.controls.cases+(json?0:totals.fixture.cases),json?59:59092)
 for(const args of (json?jsonExtra():csvExtra()))check(...args)
 const streamHashes=streams.map(([a,b],i)=>({seed:seeds[i][0],passes:seeds[i][1],
  Blood:a.digest('hex'),WATT:b.digest('hex')}))
 assert.equal(w.sha256,digest(read(w.file)),task+' binary changed during checks')
 assert.equal(ref.sha256,digest(read(ref.file)))
 return {task,oracle:ref,candidate:w,cases:ids.size,distinctInputs:seen.size,groups:totals,
   fixtures,streamHashes,disagreements:mismatches.length,mismatches}
}
const results=tasks.map(compare)
console.log(JSON.stringify({version:1,node:process.version,v8:process.versions.v8,seeds,results},
  (_,v)=>typeof v==='bigint'?v.toString():v,2))
if(results.some(r=>r.disagreements))process.exitCode=1
