// WATT=absolute-reviewed-cli node scripts/check-compiler-arena-ownership.mjs PRIOR_COMPILER_SOURCE
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

assert.equal(process.argv.length, 3, "Supply the prior compiler source")
const cli = resolve(process.env.WATT || "target/debug/watt")
const current = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url), "utf8")
const prior = readFileSync(resolve(process.argv[2]), "utf8")
const work = mkdtempSync(join(tmpdir(), "watt-compiler-arenas-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
function build(source, output) {
  const result = spawnSync(cli, ["build", source, "--no-cache", "-o", output], {
    cwd: work, env: defaultHostEnv, timeout: 15000,
  })
  if (result.error) throw result.error
  assert.equal(result.status, 0, result.stderr.toString())
  return new WebAssembly.Module(read(output))
}
function invoke(compiler, source, args, output, after = []) {
  put("entry.watt", source)
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args, "entry.watt", "-o", output, ...after],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    assert.equal(wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject())), 0, read("error.log").toString())
    return read(output)
  } finally { closeSync(fd) }
}

try {
  put("prior.watt", prior); put("current.watt", current)
  const old = build("prior.watt", "old.wasm")
  const ordinary = build("current.watt", "new.wasm")
  assert.deepEqual(WebAssembly.Module.exports(old), WebAssembly.Module.exports(ordinary))
  const end = current.lastIndexOf("\n)")
  assert.ok(end > 0)
  put("layout.watt", current.slice(0, end) + `
    (export "__layout_ref" (func $canonical-reference))
    (export "__layout_record" (func $canonical-record))
    (export "__layout_canon_limit" (global $canonical-limit))
    (export "__layout_hint_push" (func $hint-push))
    (export "__layout_hint_buffer" (global $hint-buffer))
    (export "__layout_hint_end" (global $hint-end))
    (export "__layout_hint_row" (global $hint-row))
    (export "__layout_hint_limit" (global $hint-limit))
    (export "__layout_select" (func $select))
    (export "__layout_report" (func $extend-report))
    (export "__layout_report_base" (global $report-base))
    (export "__layout_report_limit" (global $report-limit))
    (export "__layout_hash" (global $suite-hash))` + current.slice(end))
  const mod = build("layout.watt", "layout.wasm")
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(mod)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const fresh = () => new WebAssembly.Instance(mod, imports).exports
  const mem = api => new Uint8Array(api.memory.buffer)
  const view = api => new DataView(api.memory.buffer)
  const foreign = api => {
    const base = api.memory.grow(1) * 65536
    mem(api).fill(0xa5, base, base + 65536)
    return base
  }
  const untouched = (api, base) => assert.ok(mem(api).subarray(base, base + 65536).every(n => n === 0xa5))

  // Grow a foreign arena while the compiler still owns canonical records.
  // The next chunk must not touch the intervening foreign page.
  {
    const api = fresh(), a = 3276800
    mem(api).set([0, 1, 127], a)
    assert.equal(api.__layout_ref(a, 0), 256)
    const record = api.__layout_record(0), saved = Array.from(mem(api).subarray(record, record + 14))
    const oldLimit = api.__layout_canon_limit.value
    const other = foreign(api)
    assert.equal(other, oldLimit)
    const sig = n => [7, ...Array.from({ length: 7 }, (_, i) => 124 + ((n >> (2*i)) & 3)), 0]
    for (let i = 0; i < 2400; i++) {
      mem(api).set(sig(i), a)
      assert.equal(api.__layout_ref(a, 0), 258 + 2*i)
    }
    assert.ok(api.__layout_canon_limit.value > other + 65536)
    assert.ok(api.__layout_record(2400) >= other + 65536)
    assert.equal(api.__layout_record(0), record)
    assert.deepEqual(Array.from(mem(api).subarray(record, record + 14)), saved)
    untouched(api, other)
  }

  // Grow another arena after beginning a branch hint row. Preserve all
  // words and the active row's pointer across relocation at the boundary.
  {
    const api = fresh()
    api.__layout_hint_push(0x1234)
    const base = api.__layout_hint_buffer.value
    api.__layout_hint_row.value = base + 4
    api.__layout_hint_push(0x5678)
    const other = foreign(api)
    assert.equal(other, api.__layout_hint_limit.value)
    for (let i = 2; i < 16385; i++) api.__layout_hint_push(i)
    const moved = api.__layout_hint_buffer.value
    assert.ok(moved >= other + 65536)
    assert.equal(api.__layout_hint_row.value, moved + 4)
    assert.equal(api.__layout_hint_end.value, moved + 16385 * 4)
    assert.equal(view(api).getUint32(moved, true), 0x1234)
    assert.equal(view(api).getUint32(moved + 4, true), 0x5678)
    for (let i = 2; i < 16385; i++) assert.equal(view(api).getUint32(moved + i*4, true), i)
    untouched(api, other)
  }

  // A report initially lives in section 4. A later foreign page forces
  // the existing contiguous report to move; its digest pointer follows.
  {
    const api = fresh(), staticBase = 5242880
    api.__layout_select(4)
    api.__layout_report_base.value = staticBase
    mem(api).set([3,5,7,9,11,13,17,19], staticBase)
    api.__layout_hash.value = staticBase + 4
    const first = api.__layout_report(staticBase + 8, 65536)
    const base = api.__layout_report_base.value
    assert.equal(first, base + 8)
    assert.equal(api.__layout_hash.value, base + 4)
    assert.deepEqual([...mem(api).subarray(base, base + 8)], [3,5,7,9,11,13,17,19])
    const used = api.__layout_report_limit.value - base - 4
    mem(api).set([23,29,31], base + used - 3)
    const other = foreign(api)
    assert.equal(other, api.__layout_report_limit.value)
    const second = api.__layout_report(base + used, 16)
    const moved = api.__layout_report_base.value
    assert.ok(moved >= other + 65536)
    assert.equal(second, moved + used)
    assert.equal(api.__layout_hash.value, moved + 4)
    assert.deepEqual([...mem(api).subarray(moved, moved + 8)], [3,5,7,9,11,13,17,19])
    assert.deepEqual([...mem(api).subarray(moved + used - 3, moved + used)], [23,29,31])
    untouched(api, other)
  }

  // Actual ordinary WATT output: preserve raw branch hint relocation and
  // real suite metadata/report bytes on both C1 compilers.
  put("leaf.wat", "(module " + "(func)".repeat(128) + ' (func (export "f")))')
  const hint = String.raw`(@custom "metadata.code.branch_hint" (before code) "\01\01\01\0b\01\01")`
  const hinted = `(module
    (import-source "leaf.wat" "f" (func $f))
    (export "f" (func $f))
    ${hint}
    (func (export "main") ref.func $f drop
      block (result i32 i32) i32.const 0 i32.const 1 end if end drop))`
  assert.deepEqual(invoke(old, hinted, ["build"], "old-output.wasm"), invoke(ordinary, hinted, ["build"], "new-output.wasm"))
  const withTest = '(module (func (export "answer") (result i32) (test (args) (expect 42)) i32.const 42))'
  assert.deepEqual(invoke(old, withTest, ["test", "--emit-wasm"], "old-suite.wasm", ["--report", "old.json"]),
    invoke(ordinary, withTest, ["test", "--emit-wasm"], "new-suite.wasm", ["--report", "new.json"]))
  assert.deepEqual(read("old.json"), read("new.json"))
  console.log("PASS independent canonical/hint/report arena ownership under interleaved foreign growth, row/hash relocation, ordinary C1 hint and suite/report byte parity")
} finally {
  rmSync(work, { recursive: true, force: true })
}
