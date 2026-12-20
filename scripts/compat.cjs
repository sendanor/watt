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

// Measure typed control flow and a linked entry with an independent engine.
// Each C0 case receives a fresh target. Library lines belong to their own file.
for (const [name, lines] of [
  ["branches", [9, 10, 11, 14, 15]],
  ["generics", [12, 22, 23, 24, 25, 26, 27, 28]],
  ["linked-pair", [7]],
  ["report", [5, 6]]
]) {
  const clean = load("c3-" + name)
  const copy = load("covered-" + name)
  const tests = load("c0-" + name + "-tests")
  const flags = Module.exports(copy).filter(e => e.name.startsWith("__watt_coverage_"))
  assert.deepEqual(flags.map(e => Number(e.name.split("_").pop())).sort((a,b) => a-b), lines)
  assert.deepEqual(Module.exports(copy).filter(e => !e.name.startsWith("__watt_coverage_")), Module.exports(clean))
  const visited = new Set()
  for (const test of Module.exports(tests)) {
    const target = new Instance(copy).exports
    assert.equal(new Instance(tests, {target}).exports[test.name](), 1)
    for (const flag of flags) if (target[flag.name].value === 1) visited.add(flag.name)
  }
  assert.equal(visited.size, lines.length)
}
console.log("PASS C3 line probes across fresh C0 suite cases")

// Every WAT fixture has the same observable interface in all three builds.
// Export order can differ after expanding inline exports.
const refs = fs.readdirSync(process.argv[2]).filter(n => n.startsWith("ref-") && n.endsWith(".wasm"))
const exportsOf = m => Module.exports(m).sort((a, b) => a.name.localeCompare(b.name))
for (const file of refs) {
  const name = file.slice(3, -5)
  const reference = load("ref" + name)
  for (const stage of stages) {
    const actual = load(stage + name)
    assert.deepEqual(Module.imports(actual), Module.imports(reference), name)
    assert.deepEqual(exportsOf(actual), exportsOf(reference), name)
  }
}
const reference = new Instance(load("ref-scalars")).exports
for (const stage of stages) {
  const actual = new Instance(load(stage + "-scalars")).exports
  for (const name of Object.keys(reference)) {
    assert.equal(actual[name](), reference[name](), stage + " " + name)
  }
}
console.log("PASS", refs.length, "unchanged WAT modules and", Object.keys(reference).length, "scalar checks")

for (const stage of ["ref", ...stages]) {
  const {main, memory, grow, trap} = new Instance(load(stage + "-dispatch")).exports
  assert.equal(main(), 42)
  assert.deepEqual([...new Uint8Array(memory.buffer, 0, 4)], [40, 0, 2, 2])
  assert.throws(trap, RuntimeError)
  assert.equal(grow(), 2)
  assert.equal(grow(), 2)
  assert.equal(new Instance(load(stage + "-numeric")).exports.main(), 42)
  const segments = new Instance(load(stage + "-segments")).exports
  assert.deepEqual([...new Uint8Array(segments.memory.buffer, 0, 3)], [65, 66, 67])
  assert.equal(segments.dispatch.get(2)(), 1)
  assert.equal(segments.main(), 42)
  assert.equal(segments.dispatch.get(2)(), 42)
  assert.throws(segments.main, RuntimeError)
  const text = new Instance(load(stage + "-text")).exports
  assert.equal(text.bytes, text.memory)
  assert.equal(text["🍕"](), 42)
  assert.deepEqual([...new Uint8Array(text.bytes.buffer, 0, 12)], [...Buffer.from("Aä€🍕'"), 255])
  const native = load(stage + "-native")
  assert.deepEqual(Module.imports(native), [
    ["base", "global"], ["ram", "memory"], ["dispatch", "table"], ["value", "global"], ["inc", "function"]
  ].map(([name, kind]) => ({module: "state", name, kind})))
  const state = {
    base: 6,
    ram: new WebAssembly.Memory({initial: 1, maximum: 2}),
    dispatch: new WebAssembly.Table({initial: 1, maximum: 3, element: "anyfunc"}),
    value: new WebAssembly.Global({value: "i32", mutable: true}, 0),
    inc: x => x + 1,
  }
  const host = new Instance(native, {state}).exports
  assert.equal(host.initial.value, 6)
  assert.equal(host.memory, state.ram)
  assert.equal(host.dispatch, state.dispatch)
  assert.equal(host.value, state.value)
  assert.equal(host.inc, state.dispatch.get(0))
  assert.equal(new Uint8Array(state.ram.buffer)[6], 41)
  assert.equal(host.main(), 42)
  assert.equal(state.value.value, 42)
  const multi = new Instance(load(stage + "-multivalue")).exports
  assert.deepEqual(multi.pair(4), [4, 2n])
  assert.deepEqual(multi.branch(0), [11, 12n])
  assert.deepEqual(multi.branch(1), [40, 2n])
  assert.deepEqual(multi.choose(0), [7, 9n])
  assert.deepEqual(multi.choose(1), [7, 8n])
  assert.deepEqual(multi.folded(), [4n, 0.5])
  assert.equal(multi.repeat(8), 0)
  assert.equal(multi.identity(99), 99)
  assert.equal(multi.dead(), 42)
  assert.throws(multi.trap, RuntimeError)
  assert.equal(multi.main(), 42)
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
  const linked = new Instance(load(stage + "-linked-pair")).exports
  assert.deepEqual(linked.pair(12), [12, 2n])
  assert.equal(linked.main(), 42)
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

for (const name of ["aliases", "bindings", "linked-pair", "report", "type-only", "branches", "identity", "records", "generics", "immutable", "interfaces", "points", "link"]) {
  const cases = stages.map(stage => {
    const base = stage + "-" + name
    const report = JSON.parse(read(base + ".json"))
    assert.equal(report.implementation_sha256, hash(base))
    assert.equal(report.suite_sha256, hash(base + "-tests"))
    const suite = load(base + "-tests")
    assert.deepEqual(Module.exports(suite).map(e => e.name), report.tests.map(t => t.export ?? t.id))
    for (const other of stages) {
      const imports = {"reexport.watt":{next: x => 2 * x}}
      const target = new Instance(load(other + "-" + name), imports).exports
      const tests = new Instance(suite, {target}).exports
      for (const test of Object.values(tests)) assert.equal(test(), 1)
    }
    // Guest reports carry the original ABI names. C0 additionally tracks
    // case identity across insertions independently of the export ordinal.
    if (stage === "c0") {
      const keys = report.tests.map(t => t.id)
      assert.equal(new Set(keys).size, keys.length)
      for (const key of keys) assert.match(key, /^case_[0-9a-f]{64}$/)
      return report.tests.map(({id, export: name, ...abi}) => ({...abi, id: name}))
    }
    return report.tests
  })
  assert.deepEqual(cases[0], cases[1])
}
console.log("PASS report metadata, digests and cross-compiler suites")

// Reuse compiled C3 with a fresh instance and workspace grant for each run.
// stderr goes to the scratch directory so expected rejections stay quiet.
const { WASI } = require("node:wasi")
const root = process.argv[2]
const compiler = load("c3")
function guest(file, output) {
  const stderr = fs.openSync(path.join(root, "diagnostic"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", returnOnExit: true, stderr,
      args: ["c3.wasm", "build", file, "-o", output],
      preopens: { "/home": root },
    })
    return wasi.start(new Instance(compiler, wasi.getImportObject()))
  } finally {
    fs.closeSync(stderr)
  }
}
for (const file of refs) {
  const name = file.slice(4, -5)
  assert.equal(guest(name + ".wat", "repeat.wasm"), 0, name)
  assert.deepEqual(read("repeat.wasm"), read("c3-" + name + ".wasm"), name)
}
const invalid = fs.readFileSync("tests/compat-invalid.txt", "utf8").trimEnd().split("\n")
fs.writeFileSync(path.join(root, "keep.wasm"), "unchanged")
for (const source of invalid) {
  fs.writeFileSync(path.join(root, "invalid.wat"), source)
  assert.equal(guest("invalid.wat", "keep.wasm"), 2, source)
  assert.ok(read("diagnostic").length, source)
  assert.equal(read("keep.wasm").toString(), "unchanged", source)
}
console.log("PASS independent C3 rebuilds and", invalid.length, "rejected modules")

// Inspect the same layouts through an independent host's linear memory.
// Out-of-object addresses must trap even inside the first memory page.
for (const stage of stages) {
  const example = name => new Instance(load(stage + "-" + name)).exports
  assert.equal(example("identity").identity(-17), -17)
  assert.equal(example("branches").main(), 42)
  assert.equal(example("interfaces").read(42, 0), 42)
  assert.equal(example("link").main(), 42)
  const pair = example("generics")
  assert.equal(pair.id32, pair.same)
  assert.equal(pair.id32(42), 42)
  assert.equal(pair.id64(42n), 42n)
  assert.equal(pair.main(), 42)
  const person = example("records")
  assert.deepEqual([person.size(), person.alignment(), person.salary()], [16, 8, 8])
  assert.equal(person.age(0), 42)
  assert.equal(person.age(16), 42)
  for (const offset of [17, 32, -1, -64]) assert.throws(() => person.age(offset), RuntimeError)
  const bytes = new Uint8Array(person.memory.buffer)
  assert.deepEqual([...bytes.slice(68, 72)], [42, 0, 0, 0])
  assert.equal(bytes[84], 42)
  assert.equal(bytes[4], 0)
  const points = example("points")
  const data = new DataView(points.memory.buffer)
  data.setFloat64(0, 3.25, true)
  data.setFloat64(8, -9.5, true)
  assert.equal(points.readA(), 3.25)
  assert.equal(points.readB(), -9.5)
  const values = example("immutable")
  assert.deepEqual(values.append(3), [3, 1, 2, 3, 2, 1, 2])
  assert.deepEqual(values.append(-5), [3, 1, 2, -5, 2, 1, 2])
}
const errors = fs.readFileSync("tests/types-invalid.txt", "utf8").trimEnd().split("\n")
for (const line of errors) {
  const split = line.indexOf(" ")
  const source = line.slice(split + 1)
  fs.writeFileSync(path.join(root, "invalid.watt"), source)
  assert.equal(guest("invalid.watt", "keep.wasm"), 2, source)
  assert.ok(read("diagnostic").includes(line.slice(0, split)), line)
  assert.equal(read("keep.wasm").toString(), "unchanged")
}
console.log("PASS semantic types, structural interfaces, specialization, record bounds and immutable values")
console.log("PASS", errors.length, "invalid typed modules rejected independently")
