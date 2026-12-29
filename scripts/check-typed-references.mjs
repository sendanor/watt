// WATT-061 reference only. Run with Node 24 and WABT 1.0.41 before
// comparing the same inputs with a compiler that supports typed calls.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { readFileSync } from "node:fs"

const fixture = file => readFileSync(new URL("../tests/typed-references/" + file, import.meta.url), "utf8")
const features = ["--enable-function-references", "--enable-tail-call"]

function wabt(tool, args, input, status = 0) {
  const result = spawnSync(tool, args, { input, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, tool + "\n" + result.stderr)
  if (status) assert.ok(result.stderr.length)
  return result.stdout
}

const bytes = wabt("wat2wasm", [...features, "-", "-o", "-"], fixture("calls.wat.txt"))
wabt("wasm-validate", [...features, "-"], bytes)
wabt("wasm-validate", ["--enable-tail-call", "-"], bytes, 1)
const api = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
assert.equal(api.direct(), 42)
assert.equal(api.indirect(), 42)
assert.equal(api.main(), 42)
assert.equal(api.tail(), 42)
assert.throws(api.null_call, WebAssembly.RuntimeError)
assert.throws(api.null_tail, WebAssembly.RuntimeError)

// Require a successful parse so a spelling error cannot pass as a type error.
// Both validators must reject exactly the same bytes.
const invalid = fixture("invalid.txt").trimEnd().split("\n")
for (const source of invalid) {
  const bad = wabt("wat2wasm", [...features, "--no-check", "-", "-o", "-"], source)
  wabt("wasm-validate", [...features, "-"], bad, 1)
  assert.throws(() => new WebAssembly.Module(bad), WebAssembly.CompileError, source)
}
console.log("PASS WABT/V8 typed function references, four calls, two null traps and", invalid.length, "rejections")
