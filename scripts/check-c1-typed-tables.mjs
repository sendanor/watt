// WATT=absolute-reviewed-cli node scripts/check-c1-typed-tables.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-tables-"))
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
    (type $U (func (result i64)))
    (table $main 3 6 (ref null $T))
    (table $inline (ref null $T) (elem (ref.func $other)))
    (table $plain 3 funcref)
    (func $answer (type $T) i32.const 42)
    (func $other (type $T) i32.const 17)
    (elem (table $main) (i32.const 0) (ref $T) (ref.func $answer))
    (elem $passive (ref $T) (ref.func $other))
    (elem declare (ref $T) (ref.func $answer))
    (elem (table $plain) (i32.const 0) (ref $T) (ref.func $answer))
    (func (export "initial") (result i32) i32.const 0 table.get $main call_ref $T)
    (func (export "indirect") (result i32) i32.const 0 call_indirect $main (type $T))
    (func (export "wrong_indirect") (result i64) i32.const 0 call_indirect $main (type $U))
    (func (export "inline") (result i32) i32.const 0 table.get $inline call_ref $T)
    (func (export "empty") (result i32) i32.const 1 table.get $main ref.is_null)
    (func (export "set") i32.const 1 ref.func $answer table.set $main)
    (func (export "get") (result i32) i32.const 1 table.get $main call_ref $T)
    (func (export "init") i32.const 1 i32.const 0 i32.const 1 table.init $main $passive elem.drop $passive)
    (func (export "copy") i32.const 2 i32.const 0 i32.const 1 table.copy $main $inline)
    (func (export "copy_plain") i32.const 1 i32.const 2 i32.const 1 table.copy $plain $main)
    (func (export "get_copy") (result i32) i32.const 2 table.get $main call_ref $T)
    (func (export "get_plain") (result i32) i32.const 1 call_indirect $plain (type $T))
    (func (export "grow") (result i32) ref.func $answer i32.const 2 table.grow $main)
    (func (export "size") (result i32) table.size $main)
    (func (export "fill") i32.const 3 ref.null $T i32.const 2 table.fill $main)
    (func (export "check_fill") (result i32) i32.const 3 table.get $main ref.is_null))`
  const e = compileBoth(compilers, source)
  assert.equal(e.initial(), 42); assert.equal(e.indirect(), 42)
  assert.throws(() => e.wrong_indirect(), WebAssembly.RuntimeError)
  assert.equal(e.inline(), 17); assert.equal(e.empty(), 1)
  e.set(); assert.equal(e.get(), 42); e.init(); assert.equal(e.get(), 17)
  assert.throws(() => e.init(), WebAssembly.RuntimeError)
  e.copy(); assert.equal(e.get_copy(), 17); e.copy_plain(); assert.equal(e.get_plain(), 17)
  assert.equal(e.size(), 3); assert.equal(e.grow(), 3); assert.equal(e.size(), 5)
  e.fill(); assert.equal(e.check_fill(), 1)
  assert.equal(e.grow(), -1); assert.equal(e.size(), 5)
  // Actual imported table from another instance with different source type
  // numbering; the engine checks the canonical structural element type.
  const provider = compileBoth(compilers, `(module (type $A (func (result i32)))
    (table $p (export "value") 2 3 (ref null $A))
    (func $f (type $A) i32.const 51)
    (elem (i32.const 0) (ref $A) (ref.func $f)))`)
  const consumer = `(module (type $Unused (func))
    (type $T (func (result i32)))
    (import "env" "value" (table $imported 2 3 (ref null $T)))
    (func (export "main") (result i32) i32.const 0 table.get $imported call_ref $T))`
  assert.equal(compileBoth(compilers, consumer, 0, { env: provider }).main(), 51)
  for (const bad of [
    '(table 1 (ref $T))',
    '(table (ref $T) (elem (ref.func $answer)))',
    '(table 1 0 (ref null $T))',
    '(table 1 (ref null $T)) (elem (i32.const 0) (ref $U) (ref.func $other))',
    '(table 1 (ref null $T)) (elem (i32.const 0) (ref $T) (ref.null $T))',
    '(table 1 (ref null $T)) (elem (i32.const 0) (ref null $T) (ref.func $other))',
    '(table 1 (ref null $T)) (func i32.const 0 ref.func $other table.set 0)',
    '(table 1 (ref null $T)) (func ref.func $other i32.const 1 table.grow 0 drop)',
    '(table 1 (ref null $T)) (func i32.const 0 ref.null $U i32.const 1 table.fill 0)',
    '(table $t 1 (ref null $T)) (table $u 1 (ref null $U)) (func i32.const 0 i32.const 0 i32.const 1 table.copy $t $u)',
    '(table $t 1 (ref null $T)) (table $p 1 funcref) (func i32.const 0 i32.const 0 i32.const 1 table.copy $t $p)',
    '(table $t 1 (ref null $T)) (elem $seg (ref $U) (ref.func $other)) (func i32.const 0 i32.const 0 i32.const 1 table.init $t $seg)',
    '(table $t 1 (ref null $T)) (elem $seg funcref (ref.func $answer)) (func i32.const 0 i32.const 0 i32.const 1 table.init $t $seg)',
  ]) compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
    (func $answer (type $T) i32.const 42) (func $other (type $U) i64.const 17)
    (elem declare func $answer $other) ${bad})`, 2)
  compileBoth(compilers, '(module (type $T (func)) (import "e" "t" (table 1 (ref $T) (ref.null $T))))', 2)
  // Preserve old plain-table encodings exactly on the same fixtures.
  const ordinary = [
    '(module (table 1 3 funcref) (func $f (result i32) i32.const 1) (elem (i32.const 0) $f) (func (export "main") (result i32) i32.const 0 call_indirect (result i32)))',
    '(module (func $f) (table funcref (elem $f)))',
    '(module (table 1 externref) (elem (i32.const 0) externref (ref.null extern)))',
    '(module (table 2 funcref) (func $f) (elem $seg func $f) (func i32.const 0 i32.const 0 i32.const 1 table.init 0 $seg elem.drop $seg))',
    '(module (import "e" "t" (table 1 2 funcref)))',
  ]
  let prior
  if (process.env.WATT_TYPED_TABLE_PRIOR) {
    put("prior.watt", readFileSync(process.env.WATT_TYPED_TABLE_PRIOR))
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
  console.log("PASS C2=C3, nullable concrete tables, active/passive/declarative/inline, typed import/indirect and bulk subtype, 14 rejection+rollback and 5 ordinary parity", prior ? "against prior" : "C1=C3")
} finally {
  rmSync(work, { recursive: true, force: true })
}
