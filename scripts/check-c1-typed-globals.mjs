// WATT=absolute-reviewed-cli node scripts/check-c1-typed-globals.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-globals-"))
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
    (global $default (ref $T) (ref.func $answer))
    (global $empty (ref null $T) (ref.null $T))
    (global $nullable (mut (ref null $T)) (ref.func $answer))
    (global $nonnull (mut (ref $T)) (ref.func $other))
    (func $answer (type $T) i32.const 42)
    (func $other (type $T) i32.const 17)
    (func (export "initial") (result i32) global.get $default call_ref $T)
    (func (export "empty") (result i32) global.get $empty ref.is_null)
    (func (export "mut_nullable") (result i32) global.get $nullable call_ref $T)
    (func (export "clear") ref.null $T global.set $nullable)
    (func (export "is_clear") (result i32) global.get $nullable ref.is_null)
    (func (export "reset") ref.func $answer global.set $nullable)
    (func (export "mut_nonnull") (result i32) global.get $nonnull call_ref $T)
    (func (export "change") ref.func $answer global.set $nonnull))`
  const e = compileBoth(compilers, source)
  assert.equal(e.initial(), 42); assert.equal(e.empty(), 1)
  assert.equal(e.mut_nullable(), 42); e.clear(); assert.equal(e.is_clear(), 1)
  assert.throws(() => e.mut_nullable(), /null/i)
  e.reset(); assert.equal(e.mut_nullable(), 42)
  assert.equal(e.mut_nonnull(), 17); e.change(); assert.equal(e.mut_nonnull(), 42)
  // Actual imported typed global, not an arbitrary JavaScript reference.
  // Source and consumer type numbering deliberately differ.
  const provider = compileBoth(compilers, `(module (type $A (func (result i32)))
    (global $provided (export "value") (ref $A) (ref.func $f))
    (func $f (type $A) i32.const 51))`)
  const consumer = `(module (type $Unused (func))
    (type $T (func (result i32)))
    (import "env" "value" (global $imported (ref $T)))
    (global $copy (ref null $T) (global.get $imported))
    (global $exact (ref $T) (global.get $imported))
    (func (export "main") (result i32)
      global.get $copy call_ref $T global.get $exact call_ref $T i32.add))`
  assert.equal(compileBoth(compilers, consumer, 0, { env: provider }).main(), 102)
  // An indexed null and an immutable imported function reference both
  // widen to funcref. The same check applies to global and element values.
  for (const kind of ["global", "elem"]) {
    const source = (init, imported = "", target = "funcref") => `(module
      (type $Unused (func)) (type $T (func (result i32)))
      ${imported}
      ${kind === "global" ? `(global $value ${target} (${init}))`
        : `(table $t 1 ${target}) (elem (i32.const 0) ${target} (${init}))`}
      (func (export "empty") (result i32)
        ${kind === "global" ? "global.get $value" : "i32.const 0 table.get $t"} ref.is_null))`
    const imported = '(import "env" "value" (global $g (ref $T)))'
    for (const [wat, status, expected] of [
      [source("ref.null $T"), 0, 1],
      [source("global.get $g", imported), 0, 0],
      [source("ref.null extern"), 2],
      [source("global.get $g", imported.replace("(ref $T)", "(mut (ref $T))")), 2],
      [source("ref.null func", "", "(ref null $T)"), 2],
    ]) {
      const imports = { env: provider }
      const result = compileBoth(compilers, wat, status, imports)
      const sentinel = Buffer.from("preserve reference module")
      put("c0.wasm", sentinel)
      const native = spawnSync(cli, ["build", "entry.watt", "--no-cache", "-o", "c0.wasm"], {
        cwd: work, env: defaultHostEnv, timeout: 15000,
      })
      if (native.error) throw native.error
      assert.equal(native.status, status, wat + ": " + native.stderr.toString())
      if (status) assert.deepEqual(read("c0.wasm"), sentinel)
      else {
        const c0 = new WebAssembly.Instance(new WebAssembly.Module(read("c0.wasm")), imports)
        assert.equal(c0.exports.empty(), expected)
        assert.equal(result.empty(), expected)
      }
    }
  }
  console.log("PASS C0/C1/C3 global and element widening, 4 values and 6 rejections with rollback")
  for (const bad of [
    '(global (ref $T) (ref.null $T))',
    '(global (ref null $T) (ref.null $U))',
    '(global (ref $T) (ref.func $other))',
    '(global (ref null $T) (ref.func $other))',
    '(global (ref null $T) (ref.null func))',
    '(global (ref null $T) (i32.const 0))',
    '(global $g (ref $T) (ref.func $answer)) (func ref.func $answer global.set $g)',
    '(global $g (mut (ref $T)) (ref.func $answer)) (func ref.null $T global.set $g)',
    '(global $g (mut (ref null $T)) (ref.func $answer)) (func ref.func $other global.set $g)',
    '(global $g (ref $T) (ref.func $answer)) (global (ref $T) (global.get $g))',
    '(table 1 (ref $T))',
  ]) compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
    (func $answer (type $T) i32.const 42) (func $other (type $U) i64.const 17)
    (elem declare func $answer $other) ${bad})`, 2)
  for (const [imported, result] of [
    ["(ref null $T)", "(ref $T)"],
    ["(ref $U)", "(ref null $T)"],
    ["(mut (ref $T))", "(ref null $T)"],
  ]) compileBoth(compilers, `(module (type $T (func (result i32))) (type $U (func (result i64)))
    (import "env" "value" (global $g ${imported}))
    (global ${result} (global.get $g)))`, 2)
  // Ordinary scalar, nominal and plain reference globals retain identical
  // binary bytes against the exact predecessor when supplied by QA.
  const ordinary = [
    '(module (global $g (mut i32) (i32.const 1)) (func (export "main") (result i32) global.get $g))',
    '(module (distinct $Id i32) (global $g $Id (i32.const 9)) (func (export "main") (result i32) global.get $g unwrap $Id))',
    '(module (func $f) (global funcref (ref.func $f)) (global funcref (ref.null func)))',
    '(module (import "e" "g" (global $g i64)) (global i64 (global.get $g)))',
    '(module (global v128 (v128.const i32x4 0 1 2 3)))',
  ]
  let prior
  if (process.env.WATT_TYPED_GLOBAL_PRIOR) {
    put("prior.watt", readFileSync(process.env.WATT_TYPED_GLOBAL_PRIOR))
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
  console.log("PASS C2=C3, concrete immutable/mutable globals, actual typed import covariance, null trap, 14 rejection+rollback and 5 ordinary parity", prior ? "against prior" : "C1=C3")
} finally {
  rmSync(work, { recursive: true, force: true })
}
