// Standalone reference only. Neither compiler nor a WATT host is invoked.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { readFileSync } from "node:fs"

const read = file => readFileSync(new URL(file, import.meta.url), "utf8")
const features = ["--enable-memory64", "--enable-multi-memory"]
const page = 65536

function run(tool, args, input, expected = 0) {
  const result = spawnSync(tool, args, { input, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, [tool, ...args, result.stderr.toString()].join(" "))
  if (expected) assert.ok(result.stderr.toString().trim())
  return result.stdout
}

function assemble(source, valid = true) {
  const args = [...features, "-", "-o", "-"]
  if (!valid) {
    run("wat2wasm", args, source, 1)
    // Both binary validators must reject the same module independently.
    args.unshift("--no-check")
  }
  const bytes = run("wat2wasm", args, source)
  run("wasm-validate", [...features, "-"], bytes, valid ? 0 : 1)
  assert.equal(WebAssembly.validate(bytes), valid, source)
  return bytes
}

const instance = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
const image = memory => Buffer.from(new Uint8Array(memory.buffer))

function access() {
  const scalar = assemble(read("../multi-memory/scalar.wat.txt"))
  assert.deepEqual(assemble(read("../multi-memory/zero.wat.txt")), scalar)
  const control = instance(scalar)
  const e = instance(assemble(read("access.wat.txt")))
  assert.equal(control.main(), 42)
  assert.equal(e.main(), 42)
  const before = image(control.bytes)
  assert.equal(before.length, page)
  assert.deepEqual(image(e.bytes), before)
  assert.equal(e.pages(), 1n)
  assert.equal(e.grow(0n), 1n)
  for (const address of [65534n, 1n << 32n, -1n]) {
    assert.throws(() => e.edge(address), WebAssembly.RuntimeError)
    assert.deepEqual(image(e.bytes), before)
  }
  assert.throws(e.far, WebAssembly.RuntimeError)
  assert.deepEqual(image(e.bytes), before)
  assert.equal(e.grow(1n), 1n)
  assert.equal(e.pages(), 2n)
  const grown = Buffer.concat([before, Buffer.alloc(page)])
  assert.deepEqual(image(e.bytes), grown)
  e.edge(65534n)
  grown.writeUInt16LE(0x1234, page - 1)
  assert.deepEqual(image(e.bytes), grown)
  assert.equal(e.grow(1n), -1n)
  assert.equal(e.pages(), 2n)
  assert.deepEqual(image(e.bytes), grown)
}

function mixed() {
  const e = instance(assemble(read("mixed.wat.txt")))
  assert.deepEqual(e.pages(), [1, 1n])
  assert.equal(e.main(), 42)
  e.patch()
  const small = Buffer.alloc(page)
  const wide = Buffer.alloc(page)
  small[5] = wide[10] = 17
  wide[5] = small[10] = 25
  wide.set([170, 187, 170, 187, 7, 7], 12)
  const check = () => {
    assert.deepEqual(image(e.small), small)
    assert.deepEqual(image(e.wide), wide)
  }
  check()
  for (const invoke of [e.badSource, e.badDestination]) {
    assert.throws(invoke, WebAssembly.RuntimeError)
    check()
  }
  assert.deepEqual(e.grow(), [1, 1n])
  const grown = [small, wide].map(bytes => Buffer.concat([bytes, Buffer.alloc(page)]))
  assert.deepEqual([image(e.small), image(e.wide)], grown)
  assert.deepEqual(e.grow(), [-1, -1n])
  assert.deepEqual(e.pages(), [2, 2n])
  assert.deepEqual([image(e.small), image(e.wide)], grown)
}

console.log("Node", process.version, "V8", process.versions.v8,
  "WABT", run("wat2wasm", ["--version"]).toString().trim())
access()
mixed()
// Validate the full-width maximum separately. Never instantiate this module.
assemble("(module (memory i64 0 281474976710656))")
const invalid = read("invalid.txt").split(/\r?\n/).filter(line => line && !line.startsWith(";;"))
assert.equal(invalid.length, 13)
for (const source of invalid) {
  try {
    assemble(source, false)
  } catch (error) {
    throw new Error("Invalid module check failed for " + source, { cause: error })
  }
}
console.log("PASS memory64 reference, memory32 control, mixed copies, growth, traps and", invalid.length, "rejections")
