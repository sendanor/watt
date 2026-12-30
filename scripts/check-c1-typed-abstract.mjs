// WATT=absolute-reviewed-cli node scripts/check-c1-typed-abstract.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-abstract-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
function invoke(compiler, input, output, status = 0, diagnostic = /near byte [0-9]+/) {
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", input, "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(code, status, input + ": " + error)
    if (status) assert.match(error, diagnostic)
  } finally { closeSync(fd) }
}
function compileBoth(compilers, source, status = 0, imports = {}, bytesOnly = false, diagnostic) {
  put("entry.watt", source)
  const outputs = []
  for (const [i, compiler] of compilers.entries()) {
    const out = "out" + i + ".wasm"
    const sentinel = Buffer.from("keep last good output")
    put(out, sentinel); invoke(compiler, "entry.watt", out, status, diagnostic)
    const actual = read(out)
    if (status) assert.deepEqual(actual, sentinel)
    else outputs.push(actual)
  }
  if (!status) {
    for (const output of outputs) {
      assert.ok(WebAssembly.validate(output), "independent validation")
      assert.deepEqual(output, outputs[0])
    }
    return bytesOnly ? outputs[0] : new WebAssembly.Instance(new WebAssembly.Module(outputs[0]), imports).exports
  }
}
try {
  put("compiler.watt", compilerSource)
  const build = spawnSync(cli, ["build", "compiler.watt", "--no-cache", "-o", "c1.wasm"], {
    cwd: work, env: defaultHostEnv, timeout: 15000,
  })
  if (build.error) throw build.error
  assert.equal(build.status, 0, build.stderr.toString())
  const c1 = new WebAssembly.Module(read("c1.wasm"))
  invoke(c1, "compiler.watt", "c2.wasm")
  const c2 = new WebAssembly.Module(read("c2.wasm"))
  invoke(c2, "compiler.watt", "c3.wasm")
  assert.deepEqual(read("c2.wasm"), read("c3.wasm"))
  const compilers = [c1, new WebAssembly.Module(read("c3.wasm"))]
  const source = `(module
    (type $T (func (result i32)))
    (type $Echo (func (param (ref extern)) (result (ref extern))))
    (global $f (ref func) (ref.func $answer))
    (global $nullable (ref null func) (ref.null func))
    (table $t 1 (ref func) (ref.func $answer))
    (table $p 1 (ref null func) (ref.func $answer))
    (func $answer (export "answer") (type $T) i32.const 42)
    (func $echo (type $Echo) local.get 0)
    (elem declare func $echo)
    (func (export "getfun") (result (ref func)) global.get $f)
    (func (export "fromfun") (param funcref) (result (ref func)) local.get 0 ref.as_non_null)
    (func (export "extern") (param externref) (result (ref extern)) local.get 0 ref.as_non_null)
    (func (export "extern_local") (param externref) (result (ref extern))
      (local (ref extern)) local.get 0 ref.as_non_null local.set 1 local.get 1)
    (func (export "echo") (param externref) (result (ref extern))
      local.get 0 ref.as_non_null ref.func $echo call_ref $Echo)
    (func (export "table") (result i32) i32.const 0 call_indirect $t (type $T))
    (func (export "plain_init") (result i32) i32.const 0 call_indirect $p (type $T))
    (func (export "nullable") (result i32) global.get $nullable ref.is_null)
    (func (export "on_null") (param externref) (result i32)
      block $none local.get 0 br_on_null $none drop i32.const 42 return end i32.const -1)
    (func (export "on_nonnull") (param externref) (result i32)
      block $yes (result (ref extern)) local.get 0 br_on_non_null $yes i32.const -1 return end
      drop i32.const 42)
    (func (export "exn_null") (result i32) ref.null exn ref.as_non_null drop i32.const 0)
    (tag $E (param i32))
    (func (export "catch") (result i32)
      block $caught (result i32 (ref exn))
        try_table (catch_ref $E $caught) i32.const 73 throw $E end unreachable
      end drop))`
  const e=compileBoth(compilers,source)
  const object={ value:17 }
  assert.equal(e.answer(),42); assert.equal(e.getfun()(),42)
  assert.equal(e.fromfun(e.answer)(),42); assert.throws(()=>e.fromfun(null), /null/i)
  assert.equal(e.extern(object),object); assert.equal(e.extern_local(object),object)
  assert.equal(e.echo(object),object); assert.throws(()=>e.extern(null), /null/i)
  assert.equal(e.table(),42); assert.equal(e.plain_init(),42); assert.equal(e.nullable(),1)
  for(const name of ["on_null","on_nonnull"]) {
    assert.equal(e[name](object),42); assert.equal(e[name](null),-1)
  }
  assert.throws(()=>e.exn_null(),WebAssembly.RuntimeError); assert.equal(e.catch(),73)
  for(const bad of [
    '(func (param funcref) local.get 0 ref.as_non_null call_ref $T drop)',
    '(func (local (ref extern)) local.get 0 drop)',
    '(func (local (ref extern)) ref.null extern local.set 0)',
    '(func (param (ref extern)) (local (ref func)) local.get 0 local.set 1)',
    '(global (ref func) (ref.null func))',
    '(global (ref extern) (ref.func $answer))',
    '(table 1 (ref func))',
    '(table 1 (ref extern) (ref.null extern))',
    '(table 1 (ref extern) (ref.func $answer))',
    '(func (param (ref extern)) (result (ref func)) local.get 0)',
    '(func (param (ref func)) (result (ref exn)) local.get 0)',
    '(func (local (ref exn)) local.get 0 drop)',
    '(func (param (ref (shared any))))',
  ]) compileBoth(compilers,`(module (type $T (func (result i32)))
    (func $answer (type $T) i32.const 42) (elem declare func $answer) ${bad})`,2)
  compileBoth(compilers,'(module (type $T (func)) (import "env" "t" (table 1 (ref extern))) (func i32.const 0 call_indirect 0 (type $T)))',2)
  // Direct helper instrumentation checks all stored marker and signature
  // boundaries without changing the shipped compiler exports.
  const text=compilerSource.toString("utf8"), end=text.lastIndexOf("\n)")
  assert.ok(end>0)
  put("layout.watt",text.slice(0,end)+`
    (export "__push" (func $push)) (export "__pop" (func $pop-any))
    (export "__site" (func $stack-producer)) (export "__sp" (global $sp))
    (export "__store" (func $store-wide-type)) (export "__get" (func $param-type))
    (export "__canonical" (func $canonical-reference))`+text.slice(end))
  const layout=spawnSync(cli,["build","layout.watt","--no-cache","-o","layout.wasm"],
    {cwd:work,env:defaultHostEnv,timeout:15000})
  if(layout.error) throw layout.error
  assert.equal(layout.status,0,layout.stderr.toString())
  const mod=new WebAssembly.Module(read("layout.wasm")), imports=Object.create(null)
  for(const {module:ns,name,kind} of WebAssembly.Module.imports(mod)){
    assert.equal(kind,"function"); (imports[ns] ||= Object.create(null))[name]=()=>{throw Error("unexpected host call")}
  }
  const api=new WebAssembly.Instance(mod,imports).exports
  const view=()=>new DataView(api.memory.buffer)
  api.__push(0,0); assert.equal(api.__sp.value,0)
  for(const reserved of [129,255,32771]) assert.throws(()=>api.__push(0,reserved),WebAssembly.RuntimeError)
  assert.equal(api.__sp.value,0)
  const ids=[1,127,128,252,253,254,256,32767,32768,32769,32770]
  const packed=ty=>ty===32768?0:ty===32769?129:ty===32770?255:ty
  for(const token of [0,1048576,1048592,3145664,3145680]) for(const ty of ids){
    api.__push(token,ty); const word=view().getUint32(4194304,true)
    assert.equal(word,(token?(token-1048560)/16:0)*32768+packed(ty))
    assert.equal(api.__site(word),token); assert.equal(api.__pop(0),ty)
  }
  for(let i=0;i<65536;i++)api.__push(i===65535?3145680:1048576,ids[i%ids.length])
  assert.equal(api.__sp.value,65536)
  for(let i=65535;i>=0;i--)assert.equal(api.__pop(0),ids[i%ids.length])
  const at=3276800
  view().setUint8(at,1); view().setUint8(at+2,1)
  for(const ty of [32768,32769,32770]){
    api.__store(at+1,ty);api.__store(at+3,ty)
    assert.equal(api.__get(at,0),ty);assert.equal(api.__get(at+2,0),ty)
  }
  assert.throws(()=>api.__store(at+1,32771),WebAssembly.RuntimeError)
  api.__store(at+1,32768);api.__store(at+3,32769)
  const first=api.__canonical(at,0);api.__store(at+1,32769)
  assert.notEqual(api.__canonical(at,0),first)
  const ordinary=[
    '(module (func (param funcref) local.get 0 ref.is_null drop))',
    '(module (global externref (ref.null extern)))',
    '(module (type $T (func)) (func (local (ref null $T)) local.get 0 drop))',
    '(module (distinct $Id i32) (func (param $v $Id) (result $Id) local.get $v))',
  ]
  let prior
  if(process.env.WATT_TYPED_ABSTRACT_PRIOR){
    put("prior.watt",readFileSync(process.env.WATT_TYPED_ABSTRACT_PRIOR))
    const result=spawnSync(cli,["build","prior.watt","--no-cache","-o","prior.wasm"],
      {cwd:work,env:defaultHostEnv,timeout:15000})
    if(result.error)throw result.error
    assert.equal(result.status,0,result.stderr.toString())
    prior=new WebAssembly.Module(read("prior.wasm"))
  }
  for(const src of ordinary){
    const current=compileBoth(compilers,src,0,{},true)
    if(prior)assert.deepEqual(current,compileBoth([prior],src,0,{},true))
  }
  console.log("PASS C2=C3, exact abstract funcref/externref/exnref refinement, local/canonical/table/catch, 14 rejection+rollback and 65536-word packed marker/signature boundaries; four ordinary parity",prior?"against prior":"C1=C3")
} finally {
  rmSync(work, { recursive: true, force: true })
}
