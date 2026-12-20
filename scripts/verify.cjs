// Use a second WebAssembly engine to check the published binary interfaces.
const assert = require("node:assert/strict")
const { readFileSync } = require("node:fs")
const { join } = require("node:path")
const { Module, Instance, LinkError } = WebAssembly

function load(name) {
  return new Module(readFileSync(join(process.argv[2], name + ".wasm")))
}

for (const [name, expected] of [["reference", 42], ["hello", 42], ["bytes", 1], ["link", 8]]) {
  const module = load(name)
  assert.deepEqual(Module.imports(module), [])
  assert.equal(new Instance(module).exports.main(), expected)
}

const release = load("release")
assert.deepEqual(Module.imports(release), [])
assert.deepEqual(Module.exports(release), [{ name: "square", kind: "function" }])
assert.equal(new Instance(release).exports.square(5), 25)

const suite = load("suite")
assert.deepEqual(Module.imports(suite), [{ module: "target", name: "square", kind: "function" }])
assert.deepEqual(Module.exports(suite), [{ name: "test_square", kind: "function" }])
const results = ["a", "b", "bad"].map(name => {
  const target = new Instance(load(name)).exports
  return new Instance(suite, { target }).exports.test_square()
})
assert.deepEqual(results, [1, 1, 0])
assert.throws(() => new Instance(suite, { target: {} }), LinkError)

for (const name of ["mixed", "control"]) {
  const module = load(name)
  assert.deepEqual(Module.imports(module), [{ module: "math.watt", name: "add", kind: "function" }])
  assert.throws(() => new Instance(module, { "math.watt": {} }), LinkError)
  const instance = new Instance(module, { "math.watt": { add: () => 99 } })
  assert.equal(instance.exports.main(), 99)
  if (name === "mixed") assert.equal(instance.exports.local(), 8)
}
console.log("PASS independent validation and execution. Suite results", results.join(","))
