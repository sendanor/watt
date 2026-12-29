// WATT=absolute-reviewed-cli node scripts/check-c1-typed-covariance.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-covariance-"))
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
    (type $T (func (result i32))) (type $Maker (func (result (ref $T))))
    (type $Pair (func (result i32 (ref $T))))
    (func $answer (type $T) i32.const 42)
    (func $make (type $Maker) ref.func $answer)
    (func $pair (type $Pair) i32.const 5 ref.func $answer)
    (elem declare func $answer $make $pair)
    (table $m 1 funcref) (elem (i32.const 0) $make)
    (func $direct (result (ref null $T)) return_call $make)
    (func $indirect (result (ref null $T)) i32.const 0 return_call_indirect $m (type $Maker))
    (func $ref (result (ref null $T)) ref.func $make return_call_ref $Maker)
    (func $multi (result i32 (ref null $T)) ref.func $pair return_call_ref $Pair)
    (func $erase (result funcref) return_call $make)
    (func (export "direct") (result i32) call $direct call_ref $T)
    (func (export "indirect") (result i32) call $indirect call_ref $T)
    (func (export "ref") (result i32) call $ref call_ref $T)
    (func (export "multi") (result i32) call $multi call_ref $T i32.add)
    (func (export "erase") (result i32) call $erase ref.is_null)
    (func (export "implicit_else") (param $which i32) (result i32)
      ref.func $answer local.get $which
      if (param (ref $T)) (result (ref null $T)) end call_ref $T)
    (func (export "branch") (param $which i32) (result i32)
      block $outer (result (ref null $T))
        block $inner (result (ref $T))
          ref.func $answer local.get $which br_table $inner $outer
        end
      end call_ref $T)
    (func (export "reverse") (param $which i32) (result i32)
      block $outer (result (ref null $T))
        block $inner (result (ref $T))
          ref.func $answer local.get $which br_table $outer $inner
        end
      end call_ref $T)
    (func (export "prefix") (param $which i32) (result i32)
      block $outer (result i32 (ref null $T))
        block $inner (result i32 (ref $T))
          i32.const 5 ref.func $answer local.get $which br_table $inner $outer
        end
      end call_ref $T i32.add))`
  const e=compileBoth(compilers,source)
  for(const name of ["direct","indirect","ref"]) assert.equal(e[name](),42)
  assert.equal(e.multi(),47); assert.equal(e.erase(),0)
  for(const x of [0,1,7]) {
    assert.equal(e.implicit_else(x),42); assert.equal(e.branch(x),42)
    assert.equal(e.reverse(x),42); assert.equal(e.prefix(x),47)
  }
  for(const bad of [
    '(func (result (ref $T)) return_call $nullable)',
    '(func (result (ref $T)) ref.func $nullable return_call_ref $N)',
    '(func (result (ref $T)) i32.const 0 return_call_indirect $m (type $N))',
    '(func (result (ref null $U)) return_call $make)',
    '(func (result i32 (ref null $T)) ref.func $make return_call_ref $M)',
    '(func return_call $make)',
    '(func (param (ref null $T)) (result (ref $T)) local.get 0 i32.const 0 if (param (ref null $T)) (result (ref $T)) ref.as_non_null end)',
    '(func (param (ref null $T)) block $o (result (ref null $T)) block $i (result (ref $T)) local.get 0 i32.const 0 br_table $o $i end end drop)',
    '(func block $o (result (ref null $U)) block $i (result (ref $T)) ref.func $answer i32.const 0 br_table $i $o end unreachable end drop)',
    '(func block $o (result i32 (ref null $T)) block $i (result (ref $T)) ref.func $answer i32.const 0 br_table $i $o end drop i32.const 0 ref.null $T end drop drop)',
    '(func (result i32) return_call $nominal)',
    '(func block $o (result i64) block $i (result i32) unreachable br_table $i $o end drop unreachable end drop)',
  ]) compileBoth(compilers,`(module (distinct $Id i32)
    (type $T (func (result i32))) (type $U (func (result i64)))
    (type $M (func (result (ref $T)))) (type $N (func (result (ref null $T))))
    (func $answer (type $T) i32.const 42) (func $make (type $M) ref.func $answer)
    (func $nullable (type $N) ref.null $T) (func $nominal (result $Id) i32.const 1 wrap $Id)
    (elem declare func $answer $make $nullable) (table $m 1 funcref) (elem (i32.const 0) $nullable)
    ${bad})`,2)
  console.log("PASS C2=C3, concrete tail direct/indirect/ref and multi-result covariance; implicit else, both branch-table target orders and mixed prefix; 12 denials including nominal/scalar/arity and rollback")
} finally {
  rmSync(work, { recursive: true, force: true })
}
