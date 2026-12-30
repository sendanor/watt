// WATT=absolute-reviewed-cli node scripts/check-typed-signature-layout.mjs PRIOR_COMPILER_SOURCE
// Export the actual compiler helpers only in a test-owned binary.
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
const work = mkdtempSync(join(tmpdir(), "watt-signature-layout-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
const build = (source, output) => {
  const result = spawnSync(cli, ["build", source, "--no-cache", "-o", output], {
    cwd: work, env: defaultHostEnv, timeout: 15000,
  })
  if (result.error) throw result.error
  assert.equal(result.status, 0, result.stderr.toString())
  return new WebAssembly.Module(read(output))
}
function invoke(compiler, source, status, output) {
  put("entry.watt", source)
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", "entry.watt", "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(actual, status, error)
    return error
  } finally { closeSync(fd) }
}

try {
  put("prior.watt", prior)
  put("current.watt", current)
  const old = build("prior.watt", "old.wasm")
  const ordinary = build("current.watt", "new.wasm")
  assert.deepEqual(WebAssembly.Module.exports(old), WebAssembly.Module.exports(ordinary))
  const end = current.lastIndexOf("\n)")
  assert.ok(end > 0)
  put("layout.watt", current.slice(0, end) + `
    (export "__layout_store" (func $store-wide-type))
    (export "__layout_get" (func $param-type))
    (export "__layout_prefix" (func $same-prefix))
    (export "__layout_same" (func $same-types))
    (export "__layout_signature" (func $same-signature))
    (export "__layout_copy" (func $copy-signature))
    (export "__layout_emit" (func $emit-signature-type))` + current.slice(end))
  const layout = build("layout.watt", "layout.wasm")
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(layout)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const api = new WebAssembly.Instance(layout, imports).exports
  const memory = () => new Uint8Array(api.memory.buffer)
  const a = 3276800, b = a + 128, c = b + 128
  assert.equal(memory().length, 210 * 65536)
  const scalar = [2, 127, 126, 1, 125]
  memory().set(scalar, a)
  api.__layout_copy(b, a)
  assert.equal(api.__layout_signature(a, b), 1)
  assert.equal(api.__layout_get(b, 1), 126)
  assert.equal(memory().length, 210 * 65536, "scalar allocation must not grow")
  // The six range endpoints have distinct sidecar cells, including the
  // final declaration byte. Store near every edge and read the actual ID.
  const cells = [3276800, 3817599, 7600000, 7600127, 7800000, 8324287]
  for (let i = 0; i < cells.length; i++) api.__layout_store(cells[i], 256 + i)
  assert.equal(memory().length, 243 * 65536)
  for (let i = 0; i < cells.length; i++) assert.equal(api.__layout_get(cells[i] - 1, 0), 256 + i)
  for (const cell of [3276799, 3817600, 7599999, 7600128, 7799999, 8324288])
    assert.throws(() => api.__layout_store(cell, 256), WebAssembly.RuntimeError)
  for (const id of [32768, 32769, 32770]) {
    api.__layout_store(a + 1, id)
    assert.equal(api.__layout_get(a, 0), id)
  }
  for (const invalid of [255, 32771, -1])
    assert.throws(() => api.__layout_store(a + 1, invalid), WebAssembly.RuntimeError)
  // Two identical marker layouts do not imply equal concrete IDs.
  memory().set(scalar, a); memory().set(scalar, b)
  api.__layout_store(a + 1, 256)
  api.__layout_store(b + 1, 257)
  assert.equal(memory()[a + 1], 255)
  assert.equal(memory()[b + 1], 255)
  assert.equal(api.__layout_prefix(a, b, 1), 0)
  assert.equal(api.__layout_same(a, b), 0)
  assert.equal(api.__layout_signature(a, b), 0)
  api.__layout_store(b + 1, 256)
  assert.equal(api.__layout_signature(a, b), 1)
  api.__layout_store(a + 4, 32767)
  assert.equal(api.__layout_signature(a, b), 0)
  api.__layout_copy(b, a)
  assert.equal(api.__layout_get(b, 0), 256)
  assert.equal(api.__layout_get(b + 3, 0), 32767)
  assert.equal(api.__layout_signature(a, b), 1)
  // Scalar overwrite masks old shadow data; copying into the same or a
  // previously used slot must not resurrect stale identities.
  memory()[b + 1] = 127
  assert.equal(api.__layout_get(b, 0), 127)
  assert.equal(api.__layout_signature(a, b), 0)
  api.__layout_copy(a, a)
  assert.equal(api.__layout_get(a, 0), 256)
  assert.throws(() => api.__layout_copy(a + 1, a), WebAssembly.RuntimeError)
  assert.throws(() => api.__layout_emit(256), WebAssembly.RuntimeError)
  // The original maximum of 126 values still fits in one signature slot.
  memory().fill(127, c, c + 128)
  memory()[c] = 126; memory()[c + 127] = 0
  api.__layout_store(c + 126, 8447)
  api.__layout_copy(b, c)
  assert.equal(api.__layout_get(b, 125), 8447)
  assert.equal(api.__layout_signature(b, c), 1)
  assert.equal(memory().length, 243 * 65536)

  // Independently compile ordinary programs with both real C1 binaries.
  // Keep the emitted bytes and diagnostic offsets identical.
  const scalarModule = "(module (func (export \"main\") (result i32) i32.const 42))"
  const indirect = "(module (type $T (func (result i32))) (table 1 funcref) (func $f (type $T) i32.const 42) (elem (i32.const 0) func $f) (func (export \"main\") (result i32) i32.const 0 call_indirect (type $T)))"
  for (const input of [scalarModule, indirect]) {
    invoke(old, input, 0, "old-output.wasm")
    invoke(ordinary, input, 0, "new-output.wasm")
    assert.deepEqual(read("old-output.wasm"), read("new-output.wasm"))
    const instance = new WebAssembly.Instance(new WebAssembly.Module(read("new-output.wasm")))
    assert.equal(instance.exports.main(), 42)
  }
  const previous = read("new-output.wasm")
  const wrong = "(module (func $f (param i64)) (func i32.const 5 call $f))"
  assert.equal(invoke(old, wrong, 2, "old-output.wasm"), invoke(ordinary, wrong, 2, "new-output.wasm"))
  assert.deepEqual(read("new-output.wasm"), previous)
  // The baseline rejects concrete references. Current C1 must still
  // preserve the same scalar bytes on a genuinely unsupported proposal.
  for (const source of readFileSync(new URL("../tests/typed-references/ordinary.txt", import.meta.url), "utf8").trim().split("\n")) {
    assert.match(invoke(old, source, 2, "old-output.wasm"), /near byte [0-9]+/)
    assert.deepEqual(read("old-output.wasm"), previous)
  }
  const shared = "(module (func (param (ref null (shared any)))))"
  assert.match(invoke(ordinary, shared, 2, "new-output.wasm"), /near byte [0-9]+/)
  assert.deepEqual(read("new-output.wasm"), previous)
  for (const source of readFileSync(new URL("../tests/references/disabled.txt", import.meta.url), "utf8").trim().split("\n")) {
    assert.match(invoke(old, source, 2, "old-output.wasm"), /near byte [0-9]+/)
    assert.deepEqual(read("old-output.wasm"), previous)
    invoke(ordinary, source, 0, "new-output.wasm")
    assert.ok(WebAssembly.validate(read("new-output.wasm")))
  }
  console.log("PASS lazy signature sidecar, 6 range boundaries, canonical identity/copy/reuse, 126-value cap, emission denial and C1 scalar/indirect byte parity")
} finally {
  rmSync(work, { recursive: true, force: true })
}
