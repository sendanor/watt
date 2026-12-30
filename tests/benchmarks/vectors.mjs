// The same bytes feed strict acceptance, boundary edits and the upstream compatibility check.
// Only the strict cohorts interpret count and span as expected results.
import assert from 'node:assert/strict'
import {readFileSync as read} from 'node:fs'
import {WASI} from 'node:wasi'
import {data,hash,generate,reference,reject,corpora} from './watt-benchmarks/fair/data.mjs'
export const manifest = JSON.parse(read('manifest.json'))
const spec = manifest.csv
const raw = read('watt-benchmarks/cases/csv.jsonl')
assert.equal(hash(raw),spec.small)
const pins = JSON.parse(read('watt-benchmarks/fair/expected.json'))
assert.deepEqual(generate(),pins)
export const vectors = raw.toString().trimEnd().split('\n').map(line=>{
  const {id,hex,count,span}=JSON.parse(line)
  return {id,b:Buffer.from(hex,'hex'),count:BigInt(count),span:BigInt(span)}
})
for(const id of corpora){
  vectors.push({id,b:data(id),count:BigInt(pins[id].answer),span:BigInt(spec.spans[id])})
}
assert.equal(vectors.length,spec.cases)
assert.equal(vectors.filter(v=>v.count===reject).length,spec.rejected)
export const capacity=Math.max(...Object.values(pins).map(p=>p.bytes))
export function boundary(limit){
  assert(Number.isInteger(limit)&&limit>60000&&limit<=65536)
  const prefix=vectors.slice(0,18)
  for(const v of vectors.slice(18,26)){
    const b=Buffer.from(v.b.toString('latin1').replace(/,{65535}/g,','.repeat(limit-1)),'latin1')
    const count=reference(b,limit)
    if(limit===65536)assert.equal(count,v.count)
    prefix.push({id:v.id,b,count})
  }
  assert.equal(prefix.filter(v=>v.count===reject).length,12)
  return prefix
}
export function load(file,name,fn,cap=capacity){
  const bytes=read(file)
  const mod=new WebAssembly.Module(bytes)
  const wasi=name==='Go'?new WASI({version:'preview1',args:[],env:{},preopens:{}}):null
  if(!wasi)assert.deepEqual(WebAssembly.Module.imports(mod),[])
  const instance=new WebAssembly.Instance(mod,wasi?.getImportObject()??{})
  wasi?.initialize(instance)
  const e=instance.exports
  e.__wasm_call_ctors?.()
  const ptr=(e.blood_alloc?e.blood_alloc(cap,64):e.reserve?e.reserve(cap):1048576)>>>0
  assert(ptr>0&&ptr+cap<=e.memory.buffer.byteLength)
  const run=e[fn]
  assert.equal(run.length,fn.startsWith('b_bench_')?4:2)
  const memory=new Uint8Array(e.memory.buffer,ptr,cap)
  return {bytes,ptr,run,memory,bind(b){
    memory.set(b)
    const n=b.length
    return run.length===4?()=>run(ptr,n,0,1):()=>run(ptr,n)
  }}
}
export function verify(module,cases,field='count'){
  const {memory,ptr,run}=module
  let count=0,rejected=0
  const start=process.hrtime.bigint()
  for(const row of cases){
    memory.set(row.b)
    const got=BigInt.asUintN(64,run(ptr,row.b.length))
    count++
    if(got!==row[field])return {case_id:row.id,count,got:String(got),expected:String(row[field]),ns:Number(process.hrtime.bigint()-start)}
    if(row.count===reject)rejected++
  }
  return {case_id:null,count,rejected,ns:Number(process.hrtime.bigint()-start)}
}
if(process.argv[2]==='verify'){
  for(const v of vectors)assert.equal(reference(v.b),v.count,v.id)
  for(const n of [65536,64000,62000,62099]){
    const v=boundary(n)[19]
    assert.equal(v.id,'limit-over-eof')
    assert.equal(v.count,reject)
    assert.equal(reference(v.b,n+1),4294967296n+BigInt(n+1))
  }
  console.log('CSV oracles verified',vectors.length,spec.rejected)
}
