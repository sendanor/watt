// Independently check compiler capabilities and cross-generation test ABIs.
const assert = require("node:assert/strict")
const { readFileSync } = require("node:fs")
const { join } = require("node:path")
const { Module, Instance } = WebAssembly
const load = name => new Module(readFileSync(join(process.argv[2], name + ".wasm")))
const stages = ["c0", "c1", "c2", "c3"]
const allowed = [
  "args_sizes_get", "args_get", "fd_prestat_get", "fd_prestat_dir_name",
  "path_open", "fd_read", "fd_write", "fd_close", "proc_exit",
]
for (const stage of stages.slice(1)) {
  const compiler = load(stage)
  assert.deepEqual(Module.imports(compiler), allowed.map(name => ({
    module: "wasi_snapshot_preview1", name, kind: "function",
  })))
  assert.deepEqual(Module.exports(compiler), [
    { name: "memory", kind: "memory" }, { name: "watt_test_cases", kind: "global" }, { name: "_start", kind: "function" },
  ])
}
for (const stage of stages) {
  const suite = load(stage + "-square-suite")
  for (const target of stages) {
    const results = ["a", "b", "bad"].map(name => {
      const instance = new Instance(load(target + "-" + name))
      return new Instance(suite, { target: instance.exports }).exports.test_square()
    })
    assert.deepEqual(results, [1, 1, 0])
  }
}
console.log("PASS all 16 suite/target generation pairs returned 1,1,0")

// Rebuild under a second WASI host with only a scratch preopen.
// Only run this check with the trusted compiler built from this repository.
const { WASI } = require("node:wasi")
const wasi = new WASI({
  version: "preview1",
  args: ["c2.wasm", "build", "compiler.watt", "-o", "node.wasm"],
  preopens: { "/home": process.argv[2] },
})
// Restrict the single iovec to force the guest through partial transfers.
const imports = wasi.getImportObject()
const calls = { fd_read: 0, fd_write: 0 }
for (const op of Object.keys(calls)) {
  const transfer = imports.wasi_snapshot_preview1[op]
  imports.wasi_snapshot_preview1[op] = (fd, iov, count, result) => {
    assert.equal(count, 1)
    const memory = new DataView(command.exports.memory.buffer)
    const size = memory.getUint32(iov + 4, true)
    memory.setUint32(iov + 4, Math.min(257, size), true)
    calls[op]++
    try {
      return transfer(fd, iov, count, result)
    } finally {
      memory.setUint32(iov + 4, size, true)
    }
  }
}
const command = new Instance(load("c2"), imports)
assert.equal(wasi.start(command), 0)
assert.ok(calls.fd_read > 2 && calls.fd_write > 1)
assert.deepEqual(readFileSync(join(process.argv[2], "node.wasm")),
                 readFileSync(join(process.argv[2], "c3.wasm")))
console.log("PASS independent WASI rebuild matches C3")

// The measured compiler must reproduce both the production fixed point
// and its own line probes. No counters may persist across invocations.
function rebuild(compiler, action, output) {
  const host = new WASI({
    version: "preview1",
    args: [compiler + ".wasm", action, "compiler.watt", "-o", output + ".wasm"],
    preopens: { "/home": process.argv[2] },
  })
  const instance = new Instance(load(compiler), host.getImportObject())
  const flags = Object.entries(instance.exports)
    .filter(([name]) => name.startsWith("__watt_coverage_"))
    .map(([, flag]) => flag)
  assert.ok(flags.every(flag => flag.value === 0))
  assert.equal(host.start(instance), 0)
  return flags.filter(flag => flag.value === 1).length
}
assert.equal(rebuild("c3", "cover", "measured"), 0)
assert.ok(rebuild("measured", "build", "clean") > 0)
assert.ok(rebuild("measured", "cover", "repeat") > 0)
for (const [actual, expected] of [["clean", "c3"], ["repeat", "measured"]]) {
  assert.deepEqual(readFileSync(join(process.argv[2], actual + ".wasm")),
                   readFileSync(join(process.argv[2], expected + ".wasm")))
}
console.log("PASS measured compiler reproduces C3 and its own probes")
