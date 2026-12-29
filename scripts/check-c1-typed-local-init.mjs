// WATT=absolute-reviewed-cli node scripts/check-c1-typed-local-init.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-local-init-"))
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
  const source = `(module (type $T (func (result i32))) (func $f (type $T) i32.const 42)
    (elem declare func $f)
    (func $param (param $r (ref $T)) (result i32) local.get $r call_ref $T)
    (func (export "param") (result i32) ref.func $f call $param)
    (func (export "set") (result i32) (local $r (ref $T))
      ref.func $f local.set $r local.get $r call_ref $T)
    (func (export "tee") (result i32) (local (ref $T))
      ref.func $f local.tee 0 call_ref $T local.get 0 call_ref $T i32.add)
    (func (export "preserve") (result i32) (local $r (ref $T))
      ref.func $f local.set $r
      block local.get $r drop end
      i32.const 0 if local.get $r drop else local.get $r drop end
      loop local.get $r drop end
      local.get $r call_ref $T)
    (func (export "condition") (result i32) (local $r (ref $T))
      (if (result i32) (ref.is_null (local.tee $r (ref.func $f)))
        (then (i32.const -1)) (else (call_ref $T (local.get $r)))))
    (func (export "in_scope") (result i32) (local $r (ref $T))
      block (result i32) ref.func $f local.set $r local.get $r call_ref $T end)
    (func (export "unused") (result i32) (local (ref $T)) i32.const 5)
    (func (export "dead_set") (local (ref $T)) unreachable local.set 0 local.get 0 drop))`
  const e=compileBoth(compilers, source)
  for (const [name,n] of Object.entries({ param:42, set:42, tee:84,
    preserve:42, condition:42, in_scope:42, unused:5 })) assert.equal(e[name](), n, name)
  assert.throws(() => e.dead_set(), WebAssembly.RuntimeError)
  for (const bad of [
    '(func (local (ref $T)) local.get 0 drop)',
    '(func (local (ref $T)) unreachable local.get 0 drop)',
    '(func (local (ref $T)) block ref.func $f local.set 0 end local.get 0 drop)',
    '(func (local (ref $T)) loop ref.func $f local.set 0 end local.get 0 drop)',
    '(func (local (ref $T)) i32.const 1 if ref.func $f local.set 0 else local.get 0 drop end)',
    '(func (local (ref $T)) i32.const 1 if ref.func $f local.set 0 else ref.func $f local.set 0 end local.get 0 drop)',
    '(func (local (ref $T)) block ref.func $f local.set 0 br 0 end local.get 0 drop)',
    '(func (local (ref $T)) block unreachable local.set 0 end local.get 0 drop)',
    '(func (local (ref $T)) ref.null $T local.set 0)',
    '(func (local (ref $T)) ref.func $other local.tee 0 drop)',
    '(func (local (ref $T)) ref.func $f local.set 0) (func (local (ref $T)) local.get 0 drop)',
  ]) compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
    (func $f (type $T) i32.const 42) (func $other (type $U) i64.const 17)
    (elem declare func $f $other) ${bad})`, 2)
  // Exact existing local capacity, initialization log and last slot.
  const locals="(local (ref $T))".repeat(4096)
  const assignments=Array.from({length:4096},(_,i)=>"ref.func $f local.set "+i).join(" ")
  const capacity=`(module (type $T (func (result i32))) (func $f (type $T) i32.const 79)
    (elem declare func $f) (func (export "main") (result i32) ${locals} ${assignments} local.get 4095 call_ref $T))`
  assert.equal(compileBoth(compilers,capacity).main(),79)
  compileBoth(compilers,capacity.replace(locals,locals+"(local (ref $T))"),2,{},false,/^compiler: capacity exceeded\n$/)
  // Ordinary locals and typed defaultable locals retain prior bytes.
  const ordinary=[
    '(module (func (export "main") (param i32) (result i32) (local i32) local.get 0 local.set 1 local.get 1))',
    '(module (func (local i64) block i64.const 3 local.set 0 end local.get 0 drop))',
    '(module (type $T (func)) (func (local (ref null $T)) local.get 0 drop))',
    '(module (distinct $Id i32) (func (param $v $Id) (result $Id) (local $l $Id) local.get $v local.tee $l))',
  ]
  let prior
  if (process.env.WATT_TYPED_LOCAL_PRIOR) {
    put("prior.watt", readFileSync(process.env.WATT_TYPED_LOCAL_PRIOR))
    const result = spawnSync(cli, ["build", "prior.watt", "--no-cache", "-o", "prior.wasm"],
      { cwd: work, env: defaultHostEnv, timeout: 15000 })
    if (result.error) throw result.error
    assert.equal(result.status, 0, result.stderr.toString())
    prior = new WebAssembly.Module(read("prior.wasm"))
  }
  for (const src of ordinary) {
    const current = compileBoth(compilers, src, 0, {}, true)
    if (prior) assert.deepEqual(current, compileBoth([prior], src, 0, {}, true))
  }
  console.log("PASS C2=C3, concrete non-defaultable locals set/tee/param/condition/control, unreachable validation, frame undo, function reset, full4096 log capacity and 12 rejection+rollback; ordinary parity", prior ? "against prior" : "C1=C3")
} finally {
  rmSync(work, { recursive: true, force: true })
}
