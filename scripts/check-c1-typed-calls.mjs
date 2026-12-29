// WATT=absolute-reviewed-cli node scripts/check-c1-typed-calls.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const fixtures = new URL("../tests/typed-references/", import.meta.url)
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-calls-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
function invoke(compiler, input, output, status = 0) {
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", input, "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(code, status, input + ": " + error)
    if (status) assert.match(error, /near byte [0-9]+/)
    return error
  } finally { closeSync(fd) }
}
function compileBoth(compilers, source, status = 0) {
  put("entry.watt", source)
  const outputs = []
  for (const [i, compiler] of compilers.entries()) {
    const out = "out" + i + ".wasm"
    const sentinel = Buffer.from("keep last good output")
    put(out, sentinel)
    invoke(compiler, "entry.watt", out, status)
    const actual = read(out)
    if (status) assert.deepEqual(actual, sentinel)
    else outputs.push(actual)
  }
  if (!status) {
    for (const output of outputs) {
      assert.ok(WebAssembly.validate(output), "compiled module must validate independently")
      assert.deepEqual(output, outputs[0])
    }
    return new WebAssembly.Instance(new WebAssembly.Module(outputs[0])).exports
  }
}

try {
  put("compiler.watt", compilerSource)
  const result = spawnSync(cli, ["build", "compiler.watt", "--no-cache", "-o", "c1.wasm"], {
    cwd: work, env: defaultHostEnv, timeout: 15000,
  })
  if (result.error) throw result.error
  assert.equal(result.status, 0, result.stderr.toString())
  const c1 = new WebAssembly.Module(read("c1.wasm"))
  invoke(c1, "compiler.watt", "c2.wasm")
  const c2 = new WebAssembly.Module(read("c2.wasm"))
  invoke(c2, "compiler.watt", "c3.wasm")
  assert.deepEqual(read("c2.wasm"), read("c3.wasm"))
  const c3 = new WebAssembly.Module(read("c3.wasm"))
  const compilers = [c1, c3]
  const calls = readFileSync(new URL("calls.wat.txt", fixtures), "utf8")
  const exports = compileBoth(compilers, calls)
  for (const name of ["direct", "indirect", "main", "tail"]) assert.equal(exports[name](), 42)
  for (const name of ["null_call", "null_tail"]) assert.throws(() => exports[name](), /null/i)
  const ordinary = readFileSync(new URL("ordinary.txt", fixtures), "utf8").trim().split("\n")
  for (const [i, source] of ordinary.entries()) assert.equal(compileBoth(compilers, source).main(), [42,42,1][i])
  const deep = `(module
    (type $Step (func (param i32) (result i32)))
    (func $step (type $Step) (param $n i32)
      (result i32) local.get $n i32.eqz if i32.const 41 return end
      local.get $n i32.const 1 i32.sub ref.func $step return_call_ref $Step)
    (elem declare func $step)
    (func (export "main") (result i32) i32.const 20000 call $step i32.const 1 i32.add))`
  assert.equal(compileBoth(compilers, deep).main(), 42)
  // Matching concrete signatures must not depend on local type numbering.
  put("lib.watt", `(module
    (type $reply (func (result i32)))
    (func $answer (export "answer") (type $reply) i32.const 42)
    (func (export "get") (result (ref $reply)) ref.func $answer))`)
  const linked = `(module
    (type $unused (func))
    (type $entry (func (result i32)))
    (import-source "lib.watt" "get" (func $get (result (ref $entry))))
    (func (export "main") (result i32) call $get return_call_ref $entry))`
  assert.equal(compileBoth(compilers, linked).main(), 42)
  compileBoth(compilers, linked.replace("type $entry (func (result i32))", "type $entry (func (result i64))"), 2)
  const typeOnly = `(module
    (type $wrong (func (result i64)))
    (import-source "lib.watt" "answer" (type $entry (func (result i32))))
    (import-source "lib.watt" "get" (type $Getter (func (result (ref $entry)))))
    (func (export "main") (result i32) i32.const 11))`
  const named = compileBoth(compilers, typeOnly)
  const numbered = compileBoth(compilers, typeOnly.replace("ref $entry", "ref 1"))
  assert.equal(named.main(), 11); assert.equal(numbered.main(), 11)
  for (const replacement of ["ref $wrong", "ref 0", "ref null $entry"])
    compileBoth(compilers, typeOnly.replace("ref $entry", replacement), 2)
  for (const source of readFileSync(new URL("invalid.txt", fixtures), "utf8").trim().split("\n"))
    compileBoth(compilers, source, 2)
  for (const unsupported of [
    '(module (type $T (func)) (func (local (ref $T)) local.get 0 drop))',
    '(module (type $T (func)) (global (ref $T) (ref.null $T)))',
    '(module (type $T (func)) (table 1 (ref $T)))',
    '(module (type $T (func)) (func (param funcref) local.get 0 call_ref $T))',
  ]) compileBoth(compilers, unsupported, 2)
  console.log("PASS C2=C3, C1/C3 typed call_ref/return_call_ref, nullable calls/locals, deep tail, canonical linked/type-only imports and invalid/unsupported rollback")
} finally {
  rmSync(work, { recursive: true, force: true })
}
