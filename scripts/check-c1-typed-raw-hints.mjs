// WATT=absolute-reviewed-cli node scripts/check-c1-typed-raw-hints.mjs
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const compilerSource = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url))
const work = mkdtempSync(join(tmpdir(), "watt-c1-typed-raw-hints-"))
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

function compile(compiler, name, source, status = 0, mode = "build") {
  put(name, source)
  const out = "out.wasm", sentinel = Buffer.from("keep last good output")
  put(out, sentinel); invoke(compiler, name, out, status, mode)
  const data = read(out)
  if (status) { assert.deepEqual(data, sentinel); return }
  assert.ok(WebAssembly.validate(data), name + " independent validation")
  return data
}
function uleb(data, start) {
  let n = 0, shift = 0, p = start
  while (true) {
    assert.ok(p < data.length && shift < 35)
    const b = data[p++]
    n += (b & 127) * 2 ** shift
    if (!(b & 128)) return [n, p]
    shift += 7
  }
}
function hintPayload(data) {
  for (let p = 8; p < data.length;) {
    const id = data[p++]; const [size, body] = uleb(data, p)
    p = body + size; assert.ok(p <= data.length)
    if (id) continue
    const [n, name] = uleb(data, body)
    if (data.subarray(name, name+n).toString() === "metadata.code.branch_hint")
      return data.subarray(name+n, p)
  }
  assert.fail("branch hint section absent")
}
function rows(data) {
  const b = hintPayload(data); let [n, p] = uleb(b, 0), out = []
  for (let i=0; i<n; i++) {
    let f, count; [f,p]=uleb(b,p); [count,p]=uleb(b,p)
    for (let j=0; j<count; j++) {
      let off, len; [off,p]=uleb(b,p); [len,p]=uleb(b,p)
      assert.equal(len, 1); out.push([f,off,b[p++]])
    }
  }
  assert.equal(p,b.length); return out
}
const prefix = String.raw`(@metadata.code.branch_hint "\01")`
const prefix2 = String.raw`(@metadata.code.branch_hint "\00")`
const stripHints = text => text.replaceAll(prefix, "").replaceAll(prefix2, "")
const custom = payload => '(@custom "metadata.code.branch_hint" (before code) "' +
  [...payload].map(x => "\\" + x.toString(16).padStart(2, "0")).join("") + '")'
const rawSource = (text, payload) => stripHints(text).replace("(module", "(module " + custom(payload))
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
  const c3 = new WebAssembly.Module(read("c3.wasm"))
  const provider = `(module (type $T (func (result i32)))
    ${"(func)".repeat(130)}
    (func (export "f") (result i32)
      (local $r (ref null $T))
      ref.null $T local.set $r
      ${prefix} (if (result i32) (local.get $r) (then (i32.const 1)) (else (i32.const 0))) drop
      ${prefix2} (if (result i32) (i32.const 1) (then (i32.const 5)) (else (i32.const 0)))))`
    .replace("(local.get $r)", "(ref.is_null (local.get $r))")
  const standalone = `(module
    (type $T (func (result i32))) (type $U (func (result i64))) (type $Alias (func (result i64)))
    (import "env" "typed" (func $typed (param (ref null $T))))
    (import "env" "f" (func $f (result i32)))
    (table $t 1 (ref null $U))
    (func $wide (type $U) i64.const 17)
    (elem (i32.const 0) (ref $U) (ref.func $wide))
    (func (export "main") (result i32)
      (local $r (ref null $U)) (local $sum i32)
      ref.func $wide local.set $r
      ${prefix} (if (result i32) (i32.const 1) (then (i32.const 1)) (else (i32.const 0))) local.set $sum
      block (result (ref null $U)) local.get $r end
      ref.null $Alias i32.const 1 select (result (ref null $U))
      call_ref $U i32.wrap_i64
      i32.const 0 call_indirect $t (type $U) i32.wrap_i64 i32.add
      call $f i32.add local.get $sum i32.add
      block (result i32 i32) i32.const 1 i32.const 2 end i32.add i32.add local.set $sum
      ${prefix2} (if (result i32) (i32.const 1) (then (local.get $sum)) (else (i32.const -1)))))`
  let expected
  for (const [i, compiler] of [c1,c3].entries()) {
    const providerAnnotated = compile(compiler, "provider.watt", provider)
    const providerRaw = rawSource(provider, hintPayload(providerAnnotated))
    assert.deepEqual(compile(compiler, "provider.watt", providerRaw), providerAnnotated)
    assert.equal(rows(providerAnnotated).length, 2)
    const unlinked = compile(compiler, "entry.watt", standalone)
    const raw = rawSource(standalone, hintPayload(unlinked))
    assert.deepEqual(compile(compiler, "entry.watt", raw), unlinked)
    assert.equal(rows(unlinked).length, 2)
    const env = { typed() {}, f: () => 5 }
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(unlinked), {env}).exports.main(), 43)
    const link = text => text.replace('(import "env" "f" (func $f (result i32)))',
      '(import-source "provider.watt" "f" (func $f (result i32)))')
    put("provider.watt", provider)
    const linked = compile(compiler, "entry.watt", link(standalone))
    const covered = compile(compiler, "entry.watt", link(standalone), 0, "cover")
    put("provider.watt", providerRaw)
    assert.deepEqual(compile(compiler, "entry.watt", link(raw)), linked)
    assert.deepEqual(compile(compiler, "entry.watt", link(raw), 0, "cover"), covered)
    const unlinkedRows=rows(unlinked), linkedRows=rows(linked), coveredRows=rows(covered)
    assert.equal(linkedRows.length, 4); assert.equal(coveredRows.length, 4)
    assert.ok(linkedRows.at(-2)[1] > unlinkedRows[0][1], "typed local signed index must widen")
    assert.ok(linkedRows.at(-1)[1] - linkedRows.at(-2)[1] > unlinkedRows[1][1] - unlinkedRows[0][1],
      "typed heap, block, select, call and synthetic type immediate widths must widen")
    assert.ok(coveredRows.at(-1)[1] > linkedRows.at(-1)[1], "coverage probes remap raw offsets")
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(linked), {env}).exports.main(), 43)
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(covered), {env}).exports.main(), 43)
    // Corrupt a real hint offset, so validation must stop before replacing output.
    const malformed = Buffer.from(hintPayload(unlinked))
    let off; [,off]=uleb(malformed,0); [,off]=uleb(malformed,off); [,off]=uleb(malformed,off)
    assert.ok(malformed[off] < 126); malformed[off]++
    compile(compiler, "entry.watt", link(rawSource(standalone, malformed)), 2)
    // Native imports following source aliases with typed raw declarations
    // are not represented by this scoped source ordering; fail closed.
    const interleaved = link(raw).replace('(import "env" "typed" (func $typed (param (ref null $T))))', "")
      .replace('(import-source "provider.watt" "f" (func $f (result i32)))',
        '(import-source "provider.watt" "f" (func $f (result i32))) (import "env" "typed" (func $typed (param (ref null $T))))')
    compile(compiler, "entry.watt", interleaved, 2)
    if (i===0) expected=[unlinked,linked,covered]
    else for (const [j, value] of [unlinked,linked,covered].entries()) assert.deepEqual(value,expected[j])
    console.log("raw rows", JSON.stringify({ unlinked:unlinkedRows, linked:linkedRows, covered:coveredRows }))
  }
  // Existing scalar linked raw hint regression with signed synthetic
  // block index, widened function reference index and no concrete map.
  put("scalar-leaf.watt", "(module " + "(func)".repeat(128) + ' (func (export "f")))')
  const scalarRaw = String.raw`(@custom "metadata.code.branch_hint" (before code) "\01\01\01\0b\01\01")`
  const scalar = `(module (import-source "scalar-leaf.watt" "f" (func $f))
    (export "f" (func $f)) ${scalarRaw}
    (func (export "main") ref.func $f drop
      block (result i32 i32) i32.const 0 i32.const 1 end if end drop))`
  assert.deepEqual(rows(compile(c1, "scalar.watt", scalar)), [[129,13,1]])
  console.log("PASS C2=C3, actual unlinked/raw/linked/coverage equality, nested raw module scope, widened signed/unsigned indices, malformed and interleaved rollback, scalar raw parity")
} finally {
  rmSync(work, { recursive: true, force: true })
}
