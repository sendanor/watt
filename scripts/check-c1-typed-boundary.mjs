// WATT=absolute-reviewed-cli node scripts/check-c1-typed-boundary.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
// An explicit old-source override is for reproducing the two reviewed
// bugs only, with the caller pinning that source separately.
const baseline = process.env.WATT_TYPED_BOUNDARY_BASELINE
const compilerSource = readFileSync(baseline || new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-boundary-"))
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
function compileBoth(compilers, source, status = 0) {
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
    return new WebAssembly.Instance(new WebAssembly.Module(outputs[0])).exports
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
  const collision = `(module
    (memory 1) (record $R (field $x i32))
    (type $A (func)) (type $B (func (result i32)))
    (func (param (ref null $A) (ref $B)) (result i32)
      (record.get $R $x (local.get 1))))`
  const erased = `(module (distinct $Id i32)
    (type $T (func (result $Id)))
    (func $raw (result i32) i32.const 123)
    (elem declare func $raw)
    (func (export "main") (result i32)
      ref.func $raw call_ref $T unwrap $Id))`
  if (baseline) {
    // The historical compiler returned success even though the first
    // output violates Wasm stack typing, and the second forges a nominal
    // result without the mandatory explicit wrap.
    put("entry.watt", collision)
    for (const [i, compiler] of compilers.entries()) {
      const out = "collision" + i + ".wasm"
      invoke(compiler, "entry.watt", out)
      assert.equal(WebAssembly.validate(read(out)), false)
    }
    assert.equal(compileBoth(compilers, erased).main(), 123)
    console.log("REPRODUCED old record-ID alias emits invalid Wasm; call_ref forges nominal ID 123")
  } else {
    for (const source of [collision, erased,
      '(module (distinct $Id i32) (type $T (func (result $Id))) (func ref.null $T drop))',
      '(module (distinct $Id i32) (type $T (func (param $x $Id))) (func (param (ref null $T))))',
      '(module (distinct $Id i32) (type $T (func (result $Id))) (type $Outer (func (result (ref $T)))) (func))',
      '(module (distinct $Id i32) (type $Plain (func (result i32))) (func $nominal (result $Id) i32.const 42 wrap $Id) (elem declare func $nominal) (func ref.func $nominal call_ref $Plain drop))',
    ]) compileBoth(compilers, source, 2)
    const source = `(module (memory 1) (record $R (field $x i32))
      (distinct $Id i32)
      (type $T (func (result i32)))
      (func $raw (type $T) i32.const 42)
      (elem declare func $raw)
      (func $id (param $x $Id) (result $Id) local.get $x)
      (func (export "typed") (result i32) ref.func $raw call_ref $T)
      (func (export "nominal") (result i32) i32.const 17 wrap $Id call $id unwrap $Id)
      (func (export "record") (result i32)
        (with-object $p $R 0 4 (result i32)
          (record.set $R $x (object.at $p 0) (i32.const 73))
          (record.get $R $x (readonly $R (object.at $p 0))))))`
    const api = compileBoth(compilers, source)
    assert.equal(api.typed(), 42); assert.equal(api.nominal(), 17); assert.equal(api.record(), 73)
    console.log("PASS C2=C3, record/nominal typed-boundary denials and output rollback; ordinary record/readonly, nominal direct and typed scalar intact")
  }
} finally {
  rmSync(work, { recursive: true, force: true })
}
