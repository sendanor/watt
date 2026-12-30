// Untimed checks for the combined WATT module and the unmodified Blood benchmark.
// From workloads, run node matched/check/final.mjs > matched/check/final.json.
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {createHash} from 'node:crypto'
import {blake3} from '../../watt-benchmarks/javascript/noble/blake3.js'

const read = file => readFileSync(new URL('../../'+file,import.meta.url))
const lines = file => read(file).toString('utf8').trimEnd().split('\n')
const sha256 = input => createHash('sha256').update(input).digest()
const hash = input => sha256(input).toString('hex')
const upstream = 'matched/upstream/', archived = 'watt-benchmarks/'
const expected = new Map(lines(archived+'fixtures/expected.tsv').slice(1).map(row=>{
  const [name,value,n] = row.split(/\s+/)
  return [name,{value:BigInt(value),size:Number(n)}]
}))
const controls = lines(archived+'cases/values.jsonl').map(row=>JSON.parse(row))
const pins = lines(archived+'fixtures/SHA256SUMS')
const report = {node:process.version, modules:{}, fixtures:{}, groups:{}, search:{}, escapes:[]}
function fixture(name) {
  const b = read(archived+'fixtures/'+name), digest=hash(b)
  assert(pins.includes(digest+'  '+name))
  report.fixtures[name] = {sha256:digest,bytes:b.length}
  return b
}
const files = fixture('rand_4mb.bin'), logs = fixture('regex_corpus.txt')
const capacity = Math.max(files.length,logs.length)
const U = x=>BigInt.asUintN(64,x), prime=1099511628211n, start=0xcbf29ce484222325n
const mix=(h,x)=>U((h^BigInt(x))*prime)
const tasks = ['sha256','blake3','regex_teddy','json_ndjson']

// Reuse a single instance of each program while switching workloads. This also
// checks that scratch buffers left behind by one task do not affect the next.
function load(file,lang) {
  const blob=read(file), digest=hash(blob)
  report.modules[lang]={file,sha256:digest}
  if(lang==='Blood') assert.equal(digest,'4e16646ce53285b799c4104851319725f03a0b0efb85165efa80fa4e453e61f0')
  const module=new WebAssembly.Module(blob)
  assert.deepEqual(WebAssembly.Module.imports(module),[])
  const e=new WebAssembly.Instance(module).exports
  e.__wasm_call_ctors?.()
  for(const name of tasks) assert.equal(e['b_bench_'+name].length,4)
  const p=(lang==='WATT' ? e.bench_alloc(capacity) : e.blood_alloc(capacity,64)) >>> 0
  assert(p>0 && p+capacity<=e.memory.buffer.byteLength)
  return (name,id,data,answer,full) => {
    const input=()=>Buffer.from(e.memory.buffer,p,data.length)
    const raw=()=>Buffer.from(e.memory.buffer,0,32)
    assert(data.length<=capacity)
    input().set(data)
    for(const [seed,count] of [[0,1],[0xed12ac73,3]]) {
      const label=[lang,name,id,seed,count].join(' ')
      let expected=0n
      for(let i=0;i<count;i++) expected=U(expected*prime^answer^BigInt(seed)^BigInt(i))
      if(full && lang==='WATT') raw().fill(0)
      const actual=U(e['b_bench_'+name](p,data.length,seed,count))
      assert.equal(actual,expected,label)
      if(full && lang==='WATT') assert(raw().equals(full),label+' raw digest')
      assert(input().equals(data),label+' input changed')
    }
  }
}
const watt=load(process.argv[2] || upstream+'combined.wasm','WATT')
const blood=load(archived+'blood/official.wasm','Blood')
function verify(name,group,id,data,answer,full) {
  watt(name,id,data,answer,full)
  blood(name,id,data,answer,full)
  const counts=report.groups[name]??={}
  counts[group]=(counts[group]??0)+1
}
function suite(task,bytes,result) {
  assert.deepEqual(expected.get(task),{size:bytes.length,value:result})
}
function digest(name,group,id,data,pin) {
  const full = Buffer.from(name==='sha256'?sha256(data):blake3(data))
  assert.equal(full.length,32)
  let result=start
  for(const [i,b] of full.entries()) result=U((result^BigInt(b))*mix(prime,i))
  if(pin) {
    assert.equal(full.toString('hex'),pin.digest)
    assert.equal(result,BigInt(pin.expected))
  }
  if(data===files) suite(name+'_4mb',data,result)
  verify(name,group,id,data,result,full)
}

// Independently collect every occurrence, sort by byte position and length,
// and discard occurrences that start before the previous match ends.
const terms=['GET /api/v1/users','POST /api/v1/orders','401 Unauthorized',
  '500 Internal Server Error','timeout after','connection reset','cache miss',
  'TLS handshake','rate limit','permission denied','not found','invalid token',
  'cold start','queue depth','heap grow','checksum mismatch'].map(s=>Buffer.from(s))
function search(group,id,data,pin) {
  const candidates=[]
  for(const [index,term] of terms.entries()){
    for(let i=data.indexOf(term);i>=0;i=data.indexOf(term,i+1))
      candidates.push([i,term.length,index])
  }
  candidates.sort((a,b)=>a[0]-b[0]||b[1]-a[1]||a[2]-b[2])
  let end=0,h=start,count=0
  for(const hit of candidates) {
    if(hit[0]<end) continue
    end=hit[0]+hit[1]
    h=hit.reduce(mix,h)
    count++
  }
  const value=mix(mix(h,count),data.length)
  if(pin) assert.equal(value,BigInt(pin.expected))
  if(data===logs) {
    suite('regex_teddy',data,value)
    report.search={matches:count,answer:String(value)}
    assert.equal(count,1368)
  }
  verify('regex_teddy',group,id,data,value)
}

for(const t of controls) {
  const b=Buffer.from(t.hex,'hex')
  if(t.task==='regex_teddy') search('archived',t.id,b,t)
  if(t.task==='blake3_4mb' || t.task==='sha256_4mb') digest(t.task.slice(0,-4),'archived',t.id,b,t)
}
for(const name of ['sha256','blake3']) {
  assert.equal(report.groups[name].archived,29)
  digest(name,'suite','rand_4mb.bin',files)
}
assert.equal(report.groups.regex_teddy.archived,181)
search('suite','regex_corpus.txt',logs)
for(const n of [54,57,119,120,121,255,256,257,511,512,513,1023,1024,1025,4095,4096,4097,8191,8192,8193,65535,65536,65537]) {
  const input=Buffer.from(files.subarray(0,n))
  for(const name of ['sha256','blake3']) digest(name,'boundaries',n,input)
  search('binary',n,input)
}
for(const text of ['order,amount\nA142,100.00\n','order,amount\nA142,900.00\n','Jäämeri 🌍\n東京\n']) {
  for(const name of ['sha256','blake3']) digest(name,'text',text,Buffer.from(text))
}
for(const [i,term] of terms.entries()) {
  for(let n=0;n<64;n++) {
    const prefix=Buffer.alloc(n,255)
    search('atEOF',i+'-'+n,Buffer.concat([prefix,term]))
    search('followedByNUL',i+'-'+n,Buffer.concat([prefix,term,Buffer.alloc(64)]))
  }
  for(let j=0;j<term.length;j++) {
    const decoy=Buffer.from(term)
    decoy[j]^=128
    search('oneByteChanged',i+'-'+j,decoy)
    search('decoyThenMatch',i+'-'+j,Buffer.concat([decoy,term]))
  }
  for(const other of terms) {
    search('adjacent',i,Buffer.concat([term,other]))
    for(let j=1;j<Math.min(term.length,other.length);j++)
      if(term.subarray(-j).equals(other.subarray(0,j)))
        search('overlap',i,Buffer.concat([term,other.subarray(j)]))
  }
}

// All 5! field orders of a single record, with two equivalent spellings,
// one changed message and one invalid escape. Compare decoded values in JS.
function* orders(keys) {
  if(!keys.length) yield []
  for(const key of keys)
    for(const rest of orders(keys.filter(x=>x!==key))) yield [key,...rest]
}
function value({id,ts,level,msg,lat}) {
  const message=Buffer.from(msg).reduce(mix,mix(start,id))
  return [1,id,lat,({info:1,warn:2,error:3,debug:4})[level]??5].reduce(mix,mix(message,mix(BigInt(ts),lat)))
}
const row={id:7,ts:1765000000,level:'info',msg:'GET /users',lat:100}
const other={...row,msg:'GET /items'}
assert.notEqual(value(row),value(other))
const seen=new Set()
for(const keys of orders(Object.keys(row))) {
  const order=keys.join(',')
  const plain=JSON.stringify(Object.fromEntries(keys.map(k=>[k,row[k]])))+'\n'
  for(const [variant,text,decoded] of [
    ['plain',plain,row],['escaped',plain.replace('/','\\/'),row],
    ['changed',plain.replace('/users','/items'),other],['invalid',plain.replace('/','\\q'),null]
  ]){
    seen.add(text)
    let answer
    if(decoded) {
      const record=JSON.parse(text)
      assert.deepEqual(record,decoded)
      answer=value(record)
    } else {
      assert.throws(()=>JSON.parse(text),SyntaxError)
      answer=0xdeadbeefdeadbeefn
    }
    verify('json_ndjson',variant,order,Buffer.from(text),answer)
    if(order==='id,ts,level,msg,lat'||order==='ts,level,msg,id,lat')
      report.escapes.push({order,variant,text,answer:String(answer)})
  }
}
assert.equal(seen.size,480)
assert.equal(report.escapes.length,8)
report.inputsByTask=Object.fromEntries(tasks.map(task=>[task,Object.values(report.groups[task]).reduce((a,b)=>a+b)]))
report.pairedCases=Object.values(report.inputsByTask).reduce((a,b)=>a+b)
report.checks='Each case compares both programs with independent results for one pass and a seeded three-pass batch. Raw digests are exposed by WATT only.'
console.log(JSON.stringify(report,null,2))
