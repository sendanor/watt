// Treat engines and compilers as independent witnesses. Compare observable
// behavior and ABI. Module encoding and generator identifiers can differ.
const assert = require("node:assert/strict")
const fs = require("node:fs")
const path = require("node:path")
const {createHash} = require("node:crypto")
const {Module, Instance, RuntimeError} = WebAssembly
const read = name => fs.readFileSync(path.join(process.argv[2], name))
const load = name => new Module(read(name + ".wasm"))
const hash = name => createHash("sha256").update(read(name + ".wasm")).digest("hex")
const stages = ["c0", "c3"]

for (const stage of ["ref", ...stages]) {
  const {main, memory, grow, trap} = new Instance(load(stage + "-dispatch")).exports
  assert.equal(main(), 42)
  assert.deepEqual([...new Uint8Array(memory.buffer, 0, 4)], [40, 0, 2, 2])
  assert.throws(trap, RuntimeError)
  assert.equal(grow(), 2)
  assert.equal(grow(), 2)
  assert.equal(new Instance(load(stage + "-numeric")).exports.main(), 42)
  const bulk = new Instance(load(stage + "-bulk")).exports
  assert.equal(bulk.main(), 42)
  assert.equal(bulk.answer.value, 42)
  assert.equal(bulk.table.length, 1)
  assert.deepEqual([...new Uint8Array(bulk.memory.buffer, 10, 2)], [33, 42])
  assert.throws(bulk.main, RuntimeError)
  assert.equal(bulk.saturate(), 9223372036854775807n)
  const control = new Instance(load(stage + "-control")).exports
  assert.equal(control.main(), 42)
  assert.equal(control.route(0), 42)
  assert.equal(control.route(1), 21)
  assert.equal(control.route(-1), 21)
  assert.equal(control.choose(1, 0), 5)
  assert.equal(control.choose(0, 1), 42)
  assert.equal(control.choose(0, 0), -1)
  const fp = new Instance(load(stage + "-floats")).exports
  assert.equal(fp.scale(0.5), 50.1)
  assert.equal(fp.tiny(), 2 ** -149)
  assert.equal(fp.smaller(), Number.MIN_VALUE)
  assert.equal(fp.negative(), -0)
  assert.equal(fp.zero(), 0)
  assert.equal(fp.underflow(), 0)
  assert.equal(fp.payload(), 0x7fc00001)
  assert.equal(fp.invalid(), NaN)
  assert.equal(fp.infinite(), -Infinity)
  assert.throws(fp.trap, RuntimeError)
  assert.equal(fp.tie(), 1 + 2 ** -22)
  assert.equal(fp.precision(), Math.PI)
  assert.equal(fp.large(), Number.MAX_VALUE)
  assert.equal(fp.convert(), 42)
}
console.log("PASS unchanged WAT, initialization, traps, memory, integer and floating-point results")

for (const stage of stages) {
  const local = load(stage + "-type-only")
  assert.deepEqual(Module.imports(local), [])
  assert.equal(new Instance(local).exports.main(), 42)
  const bindings = load(stage + "-bindings")
  assert.deepEqual(Module.imports(bindings), [{module:"reexport.watt", name:"next", kind:"function"}])
  const functions = new Instance(bindings, {"reexport.watt":{next: x => 2 * x}}).exports
  assert.equal(functions.local(3), 4)
  assert.equal(functions.native(3), 6)
  assert.equal(functions.sum(3), 10)
  assert.equal(functions.both, functions.sum)
}
console.log("PASS type-only, re-exported local and native bindings")

for (const name of ["aliases", "bindings", "report", "type-only"]) {
  const cases = stages.map(stage => {
    const base = stage + "-" + name
    const report = JSON.parse(read(base + ".json"))
    assert.equal(report.implementation_sha256, hash(base))
    assert.equal(report.suite_sha256, hash(base + "-tests"))
    const suite = load(base + "-tests")
    assert.deepEqual(Module.exports(suite).map(e => e.name), report.tests.map(t => t.id))
    for (const other of stages) {
      const imports = {"reexport.watt":{next: x => 2 * x}}
      const target = new Instance(load(other + "-" + name), imports).exports
      const tests = new Instance(suite, {target}).exports
      for (const test of Object.values(tests)) assert.equal(test(), 1)
    }
    return report.tests
  })
  assert.deepEqual(cases[0], cases[1])
}
console.log("PASS report metadata, digests and cross-compiler suites")
