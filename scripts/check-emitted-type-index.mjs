// WATT=absolute-reviewed-cli node scripts/check-emitted-type-index.mjs PRIOR_COMPILER_SOURCE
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
const work = mkdtempSync(join(tmpdir(), "watt-type-index-"))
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
function invoke(compiler, source, args, output) {
  put("entry.watt", source)
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args, "entry.watt", "-o", output],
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
    (export "__layout_reset" (func $reset))
    (export "__layout_type" (func $types))
    (export "__layout_count" (func $count))` + current.slice(end))
  const layout = build("layout.watt", "layout.wasm")
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(layout)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const api = new WebAssembly.Instance(layout, imports).exports
  const memory = new Uint8Array(api.memory.buffer)
  api.__layout_reset()
  memory.set([0, 1, 127], 3276800)
  // Actual returned indices cross both signed-LEB and unsigned-LEB thresholds.
  for (let i = 0; i < 130; i++) assert.equal(api.__layout_type(3276800), i)
  assert.equal(api.__layout_count(1), 130)
  for (let i = 0; i < 130; i++)
    assert.deepEqual([...memory.subarray(4456448 + i * 4, 4456448 + i * 4 + 4)], [96, 0, 1, 127])
  api.__layout_reset()
  assert.equal(api.__layout_type(3276800), 0)

  function compare(source, args = ["build"]) {
    const before = invoke(old, source, args, "old-output.wasm")
    const after = invoke(ordinary, source, args, "new-output.wasm")
    assert.deepEqual(after, before)
    return after
  }
  const wide = "(module " + "(func)".repeat(130) +
    "(type $T (func (result i32))) (table 1 funcref) (func $f (type $T) i32.const 42)" +
    "(elem (i32.const 0) func $f) (func (export \"main\") (result i32)" +
    "block (result i32 i32) i32.const 0 call_indirect (type $T) i32.const 0 end i32.add))"
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(compare(wide))).exports.main(), 42)

  // Existing raw branch-hint relocation regression: type and ref.func
  // indices grow independently after importing 129 functions.
  put("leaf.wat", "(module " + "(func)".repeat(128) + ' (func (export "f")))')
  const hint = String.raw`(@custom "metadata.code.branch_hint" (before code) "\01\01\01\0b\01\01")`
  const hinted = `(module
    (import-source "leaf.wat" "f" (func $f))
    (export "f" (func $f))
    ${hint}
    (func (export "main") ref.func $f drop
      block (result i32 i32) i32.const 0 i32.const 1 end if end drop))`
  const hintedModule = new WebAssembly.Module(compare(hinted))
  const payloads = WebAssembly.Module.customSections(hintedModule, "metadata.code.branch_hint")
  assert.equal(payloads.length, 1)
  assert.deepEqual([...new Uint8Array(payloads[0])], [1, 129, 1, 1, 13, 1, 1])
  new WebAssembly.Instance(hintedModule).exports.main()

  const withTest = '(module (func (export "answer") (result i32) (test (args) (expect 42)) i32.const 42))'
  const target = new WebAssembly.Instance(new WebAssembly.Module(compare(withTest))).exports
  const suite = new WebAssembly.Instance(new WebAssembly.Module(compare(withTest, ["test", "--emit-wasm"])), { target })
  assert.equal(Object.values(suite.exports)[0](), 1)
  const benchmark = '(module (func (export "f") (param i32) (result i32) (benchmark "time" (args 4) (expect 4)) local.get 0))'
  const benchTarget = new WebAssembly.Instance(new WebAssembly.Module(compare(benchmark))).exports
  const harness = new WebAssembly.Instance(new WebAssembly.Module(compare(benchmark, ["bench", "--emit-wasm"])), { target: benchTarget })
  assert.equal(Object.values(harness.exports)[0](4), 4)
  console.log("PASS actual emitted type indices 0..129/reset, wide block+indirect, raw hint relocation, suite and benchmark byte parity")
} finally {
  rmSync(work, { recursive: true, force: true })
}
