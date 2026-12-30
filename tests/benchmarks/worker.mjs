// Persistent host for the edit trial. Expected answers stay outside the measured guest.
import {createInterface} from 'node:readline'
import assert from 'node:assert/strict'
import {createHash} from 'node:crypto'
import {vectors,boundary,load,verify} from './vectors.mjs'
const send=x=>console.log(JSON.stringify(x))
const tail=vectors.slice(26)
let active,quick
send({ready:true,version:process.version,v8:process.versions.v8})
for await(const line of createInterface({input:process.stdin})){
  const q=JSON.parse(line)
  if(q.cmd==='prepare'){
    quick=boundary(q.limit)
    send({prepared:q.limit})
  }else if(q.cmd==='load'){
    const start=process.hrtime.bigint()
    active=load(q.file,q.lang,['WATT','Blood'].includes(q.lang)?'strict_fast':'strict')
    const load_ns=Number(process.hrtime.bigint()-start)
    const result=verify(active,quick)
    send({load_ns,quick:result})
    if(result.case_id===null)send({rest:verify(active,tail)})
    send({sha:createHash('sha256').update(active.bytes).digest('hex'),size:active.bytes.length})
  }else if(q.cmd==='suite'){
    const a=verify(active,quick), b=verify(active,tail)
    assert(!a.case_id&&!b.case_id&&a.count+b.count===59092&&a.rejected+b.rejected===46869)
    send({ns:a.ns+b.ns})
  }else if(q.cmd==='bench'){
    const input=vectors.find(v=>v.id==='blood18k')
    const results=Array(q.iterations)
    const {memory,run,ptr}=active
    memory.set(input.b)
    const size=input.b.length
    const start=process.hrtime.bigint()
    for(let i=0;i<results.length;i++)results[i]=run(ptr,size)
    const ns=Number(process.hrtime.bigint()-start)
    for(const result of results)assert.equal(BigInt.asUintN(64,result),input.count)
    send({ns})
  }else throw Error('Invalid request')
}
