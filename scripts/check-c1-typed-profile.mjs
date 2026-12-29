// WATT=absolute-reviewed-cli node scripts/check-c1-typed-profile.mjs
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-profile-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
function invoke(compiler, input, output, status = 0, mode = "build") {
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", mode, input, "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(code, status, input + ": " + error)
    if (status) assert.match(error, /near byte [0-9]+/)
  } finally { closeSync(fd) }
}

function compile(compiler, name, source, out="out.wasm") {
  put(name, source)
  invoke(compiler, name, out)
  return read(out)
}
const digest=bytes=>createHash("sha256").update(bytes).digest("hex")
function leb(data,p) {
  let n=0,shift=0,start=p
  while(true){
    assert.ok(p<data.length && shift<35)
    const b=data[p++];n+=(b&127)*2**shift
    if(!(b&128))return [n,p,p-start];shift+=7
  }
}
function skipType(data,p) {
  const b=data[p];p=leb(data,p)[1]
  return b===0x63 || b===0x64 ? leb(data,p)[1] : p
}
function section(data,k) {
  for(let p=8;p<data.length;){
    const id=data[p++],[n,start]=leb(data,p),end=start+n
    assert.ok(end<=data.length); if(id===k)return [start,end];p=end
  }
  assert.fail("section "+k+" absent")
}
// Independent narrow decoder for the exact typed profile fixture, not a
// second compiler/rewriter: every observed operator has an explicit case.
function operators(data) {
  const [start,end]=section(data,10)
  let [n,p]=leb(data,start),ops=[]
  for(let i=0;i<n;i++){
    let size;[size,p]=leb(data,p); const stop=p+size
    let locals;[locals,p]=leb(data,p)
    for(let j=0;j<locals;j++){p=leb(data,p)[1];p=skipType(data,p)}
    while(p<stop){
      const offset=p,op=data[p++];let width=0
      if([0x02,0x03,0x04].includes(op))p=skipType(data,p)
      else if([0x10,0x14,0x15,0x20,0x21,0x22,0x23,0x25,0x41,0xd0,0xd5,0xd6].includes(op)){
        const value=leb(data,p);p=value[1];width=value[2]
      } else if(op===0x1c){
        let count;[count,p]=leb(data,p);assert.equal(count,1);p=skipType(data,p)
      } else assert.ok([0,5,0xb,0x1a,0x6a,0xd4].includes(op),"unhandled fixture opcode "+op.toString(16))
      if(op!==0xb && op!==5)ops.push({offset,op,width})
    }
    assert.equal(p,stop)
  }
  assert.equal(p,end);return ops
}
function tableInitIndex(data) {
  let [p]=section(data,4),n
  ;[n,p]=leb(data,p);assert.equal(n,1)
  assert.deepEqual([...data.subarray(p,p+2)],[0x40,0]);p+=2
  p=skipType(data,p)
  const flags=data[p++];p=leb(data,p)[1];if(flags&1)p=leb(data,p)[1]
  assert.equal(data[p++],0xd2)
  const [target,,width]=leb(data,p)
  return [target,width]
}
const fixture=readFileSync(new URL("../tests/typed-references/profile.wat.txt",import.meta.url),"utf8")
const measure=readFileSync(new URL("../bootstrap/measure.watt",import.meta.url))
const traceEvents=[4,5,6,7,8,9,10,16384+12,0,32768,13,14,15,16,17,18,19,16384+20,1,2,3,0,32768,21]
function rewrite(driver,mode,input) {
  const arena=new Uint8Array(driver.memory.buffer);arena.set(input,0)
  const n=driver[mode](input.length);assert.ok(n>0)
  assert.deepEqual(Buffer.from(arena.subarray(0,input.length)),input)
  return Buffer.from(arena.subarray(2097152,2097152+n))
}
try {
  put("compiler.watt",compilerSource)
  const build=spawnSync(cli,["build","compiler.watt","--no-cache","-o","c1.wasm"],
    {cwd:work,env:defaultHostEnv,timeout:15000})
  if(build.error)throw build.error
  assert.equal(build.status,0,build.stderr.toString())
  const c1=new WebAssembly.Module(read("c1.wasm"))
  invoke(c1,"compiler.watt","c2.wasm")
  const c2=new WebAssembly.Module(read("c2.wasm"))
  invoke(c2,"compiler.watt","c3.wasm")
  assert.deepEqual(read("c2.wasm"),read("c3.wasm"))
  const c3=new WebAssembly.Module(read("c3.wasm"))
  const driverBytes=compile(c1,"measure.watt",measure)
  assert.deepEqual(compile(c3,"measure.watt",measure),driverBytes)
  const driverModule=new WebAssembly.Module(driverBytes)
  let prior
  if(process.env.WATT_TYPED_MERGE_PRIOR){
    put("prior.watt",readFileSync(process.env.WATT_TYPED_MERGE_PRIOR))
    const result=spawnSync(cli,["build","prior.watt","--no-cache","-o","prior.wasm"],
      {cwd:work,env:defaultHostEnv,timeout:15000})
    if(result.error)throw result.error
    assert.equal(result.status,0,result.stderr.toString())
    prior=new WebAssembly.Module(read("prior.wasm"))
  }
  for(const count of [127,128]) {
    const source=fixture.replace("(table $slot","(func)".repeat(count)+" (table $slot")
    const input=compile(c1,"entry.watt",source)
    assert.deepEqual(compile(c3,"entry.watt",source),input)
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(input)).exports.main(),42)
    const ops=operators(input);assert.equal(ops.length,22)
    for(const op of [0x14,0x15]) assert.equal(ops.find(o=>o.op===op).width,count===127?1:2)
    assert.deepEqual(tableInitIndex(input),[count,count===127?1:2])
    const select=ops.find(o=>o.op===0x1c).offset
    assert.equal(input[select+1],1)
    const bad=Buffer.from(input);bad[select+1]=2
    assert.equal(WebAssembly.validate(bad),false)
    for(const mode of ["instrument","trace"]){
      const driver=new WebAssembly.Instance(driverModule).exports
      const copy=rewrite(driver,mode,input)
      const words=new DataView(driver.memory.buffer)
      assert.equal(words.getUint32(4001200,true),ops.length)
      for(const [i,o] of ops.entries())assert.equal(words.getUint32(1048576+16*i+4,true),o.offset)
      const events=[]
      const api=new WebAssembly.Instance(new WebAssembly.Module(copy),{watt:{tick:id=>events.push(id)}}).exports
      assert.equal(api.main(),42)
      if(mode==="trace"){
        assert.deepEqual(events,traceEvents)
        assert.deepEqual(tableInitIndex(copy),[count+1,2])
      } else {
        assert.deepEqual(events,[])
        for(const [i,o] of ops.entries())assert.equal(api["__watt_hits_"+o.offset].value,i===0?2n:i===11?0n:1n)
        assert.deepEqual(tableInitIndex(copy),tableInitIndex(input))
      }
      new Uint8Array(driver.memory.buffer).set(bad)
      assert.throws(()=>driver[mode](bad.length),WebAssembly.RuntimeError)
      assert.deepEqual(Buffer.from(new Uint8Array(driver.memory.buffer).subarray(0,bad.length)),bad)
      assert.deepEqual(rewrite(driver,mode,input),copy)
      console.log("typed profile",JSON.stringify({count,mode,input:digest(input),copy:digest(copy),sites:ops.map(o=>o.offset)}))
    }
  }
  // Current develop's memory64 source and current measurement transformations
  // are explicit inputs to the merge. Compare them without a Rust rebuild.
  let priorDriver
  if(prior && process.env.WATT_TYPED_MEASURE_PRIOR){
    priorDriver=new WebAssembly.Module(compile(prior,"prior-measure.watt",readFileSync(process.env.WATT_TYPED_MEASURE_PRIOR)))
  }
  for(const name of ["access","mixed","profile-grow"]){
    const source=readFileSync(new URL("../tests/memory64/"+name+".wat.txt",import.meta.url))
    const input=compile(c1,"wide.watt",source)
    assert.deepEqual(compile(c3,"wide.watt",source),input)
    if(prior)assert.deepEqual(compile(prior,"wide.watt",source),input)
    if(name==="profile-grow" && priorDriver){
      for(const mode of ["instrument","trace"]){
        const before=rewrite(new WebAssembly.Instance(priorDriver).exports,mode,input)
        const after=rewrite(new WebAssembly.Instance(driverModule).exports,mode,input)
        assert.deepEqual(after,before)
      }
    }
    if(WebAssembly.validate(input) && name!=="profile-grow")
      assert.equal(new WebAssembly.Instance(new WebAssembly.Module(input)).exports.main(),42)
    console.log("memory64 parity",name,digest(input),"node-validate",WebAssembly.validate(input))
  }
  console.log("PASS current C2=C3 compiler/driver, typed profile 127/128 exact source offsets, trace/frame sequence, checksum42, counted sites and rejection/retry; current memory64 source/driver parity")
} finally {
  rmSync(work,{recursive:true,force:true})
}
