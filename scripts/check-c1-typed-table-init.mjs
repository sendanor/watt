// WATT=absolute-reviewed-cli node scripts/check-c1-typed-table-init.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-table-init-"))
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
  } finally { closeSync(fd) }
}
function compileBoth(compilers, source, status = 0, imports = {}, bytesOnly = false) {
  put("entry.watt", source)
  const outputs = []
  for (const [i, compiler] of compilers.entries()) {
    const out = "out" + i + ".wasm"
    const sentinel = Buffer.from("keep last good output")
    put(out, sentinel); invoke(compiler, "entry.watt", out, status)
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
    (table $first 2 (ref null $T))
    (table $nonnull 2 4 (ref $T) (ref.func $answer))
    (table $nullable 1 (ref null $T) (ref.func $other))
    (table $defaulted 1 (ref null $T) (ref.null $T))
    (table $last 1 funcref)
    (func $answer (type $T) i32.const 42)
    (func $other (type $T) i32.const 17)
    (func (export "first") (result i32) i32.const 0 table.get $first ref.is_null)
    (func (export "nonnull") (result i32) i32.const 1 table.get $nonnull call_ref $T)
    (func (export "nullable") (result i32) i32.const 0 table.get $nullable call_ref $T)
    (func (export "defaulted") (result i32) i32.const 0 table.get $defaulted ref.is_null)
    (func (export "last") (result i32) i32.const 0 table.get $last ref.is_null)
    (func (export "grow") (result i32) ref.func $other i32.const 1 table.grow $nonnull)
    (func (export "new") (result i32) i32.const 2 table.get $nonnull call_ref $T)
    (func (export "copy") i32.const 0 i32.const 2 i32.const 1 table.copy $first $nonnull)
    (func (export "copied") (result i32) i32.const 0 table.get $first call_ref $T))`
  const e = compileBoth(compilers, source)
  assert.equal(e.first(), 1); assert.equal(e.nonnull(), 42); assert.equal(e.nullable(), 17)
  assert.equal(e.defaulted(), 1); assert.equal(e.last(), 1)
  assert.equal(e.grow(), 2); assert.equal(e.new(), 17); e.copy(); assert.equal(e.copied(), 17)
  // Actual non-null table import and imported global used as an explicit
  // initializer, with canonical indices assigned differently in each module.
  const provider = compileBoth(compilers, `(module (type $A (func (result i32)))
    (table $t (export "table") 1 2 (ref $A) (ref.func $f))
    (global $g (export "global") (ref $A) (ref.func $f))
    (func $f (type $A) i32.const 51))`)
  const consumer = `(module (type $Unused (func))
    (type $T (func (result i32)))
    (import "env" "table" (table $t 1 2 (ref $T)))
    (import "env" "global" (global $g (ref $T)))
    (table $local 2 (ref $T) (global.get $g))
    (table $nullable 1 (ref null $T) (global.get $g))
    (func (export "main") (result i32)
      i32.const 0 table.get $t call_ref $T
      i32.const 1 table.get $local call_ref $T i32.add
      i32.const 0 table.get $nullable call_ref $T i32.add))`
  assert.equal(compileBoth(compilers, consumer, 0, { env: provider }).main(), 153)
  for (const bad of [
    '(table 1 (ref $T))',
    '(table 1 (ref $T) (ref.null $T))',
    '(table 1 (ref $T) (ref.func $other))',
    '(table 1 (ref null $T) (ref.null $U))',
    '(table 1 (ref null $T) (i32.const 0))',
    '(table 1 (ref $T) (ref.func $answer) (ref.func $answer))',
    '(table (ref $T) (elem (ref.func $answer)))',
    '(table 2 1 (ref $T) (ref.func $answer))',
    '(table $t 1 (ref $T) (ref.func $answer)) (func i32.const 0 ref.null $T table.set $t)',
    '(table $t 1 (ref $T) (ref.func $answer)) (func ref.null $T i32.const 1 table.grow $t drop)',
    '(table $t 1 (ref $T) (ref.func $answer)) (table $p 1 (ref null $T)) (func i32.const 0 i32.const 0 i32.const 1 table.copy $t $p)',
    '(table $t 1 (ref $T) (ref.func $answer)) (elem (ref null $T) (ref.func $answer)) (func i32.const 0 i32.const 0 i32.const 1 table.init $t 1)',
    '(table $t 1 (ref $T) (ref.func $answer)) (elem (table $t) (i32.const 0) (ref null $T) (ref.func $answer))',
  ]) compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
    (func $answer (type $T) i32.const 42) (func $other (type $U) i64.const 17)
    (elem declare func $answer $other) ${bad})`, 2)
  for (const imported of ["(ref null $T)", "(ref $U)", "(mut (ref $T))"])
    compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
      (import "env" "g" (global $g ${imported}))
      (table 1 (ref $T) (global.get $g)))`, 2)
  compileBoth(compilers, '(module (type $T (func)) (import "e" "t" (table 1 (ref $T) (ref.null $T))))', 2)
  // Existing 100 table slots and the adjacent memory namespace remain
  // independent even at both capacity boundaries.
  const manyTables = Array.from({length: 100}, (_, i) =>
    i % 2 ? '(table 1 (ref $T) (ref.func $f))' : '(table 1 (ref null $T))').join(" ")
  const manyMemories = Array.from({length: 100}, () => "(memory 0)").join(" ")
  const capacity = `(module (type $T (func (result i32))) ${manyTables} ${manyMemories}
    (func $f (type $T) i32.const 79)
    (func (export "last") (result i32) i32.const 0 table.get 99 call_ref $T)
    (func (export "memory") (result i32) memory.size 99))`
  const cap = compileBoth(compilers, capacity)
  assert.equal(cap.last(), 79); assert.equal(cap.memory(), 0)
  compileBoth(compilers, capacity.replace(manyTables, manyTables + " (table 1 funcref)"), 2)
  const ordinary = [
    '(module (table 1 3 funcref) (func $f) (elem (i32.const 0) $f))',
    '(module (func $f) (table funcref (elem $f)))',
    '(module (table 1 externref) (elem (i32.const 0) externref (ref.null extern)))',
    '(module (type $T (func)) (table 1 (ref null $T)) (func $f) (elem (i32.const 0) (ref $T) (ref.func $f)))',
    '(module (type $T (func)) (import "e" "t" (table 1 2 (ref null $T))) (table 1 (ref null $T)))',
  ]
  let prior
  if (process.env.WATT_TYPED_TABLE_INIT_PRIOR) {
    put("prior.watt", readFileSync(process.env.WATT_TYPED_TABLE_INIT_PRIOR))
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
  console.log("PASS C2=C3, concrete explicit table init/nonnull imports, actual global covariance, table order and 100+100 capacities; 18 rejection+rollback and 5 ordinary parity", prior ? "against prior" : "C1=C3")
} finally {
  rmSync(work, { recursive: true, force: true })
}
