import assert from "node:assert/strict"

const [scalar, tree, invalid] = JSON.parse(process.argv[2])
const moduleFor = bytes => new WebAssembly.Module(Uint8Array.from(bytes))
const instance = bytes => new WebAssembly.Instance(moduleFor(bytes)).exports

assert.equal(instance(scalar).main(), 42)
const api = instance(tree)
assert.equal(api.visit(0), 42)
assert.equal(api.nullable(), 1)
assert.throws(api.wrong_type, WebAssembly.RuntimeError)
assert.throws(() => api.visit(1), WebAssembly.RuntimeError) // null child
assert.throws(() => api.visit(2), WebAssembly.RuntimeError) // first out of bounds
assert.throws(() => api.visit(-1), WebAssembly.RuntimeError)
assert.equal(api.visit(0), 42)

// High input bits disappear. Bit 30 controls signed extension.
for (const [input, signed, unsigned] of [
  [0x8000002a, 42, 42],
  [0x40000000, -1073741824, 1073741824],
  [-1, -1, 2147483647],
]) {
  assert.equal(api.signed(input), signed)
  assert.equal(api.unsigned(input), unsigned)
}

assert.equal(invalid.length, 4)
for (const bytes of invalid) assert.throws(() => moduleFor(bytes), WebAssembly.CompileError)
console.log("PASS GC reference")
