// WATT=absolute-reviewed-cli node scripts/check-typed-stack-layout.mjs
// Test-only exports expose the actual compiler stack helpers, not a second
// implementation. The ordinary C1 artifact retains its original exports.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"
import { checkLayoutTargets } from "./layout-targets.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const original = readFileSync(new URL("../bootstrap/compiler.watt", import.meta.url), "utf8")
const work = mkdtempSync(join(tmpdir(), "watt-stack-layout-"))
const put = (name, data) => writeFileSync(join(work, name), data)
const read = name => readFileSync(join(work, name))
const run = (args, status) => {
  const result = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, timeout: 15000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, result.stderr.toString())
  return result.stdout.toString()
}
const build = (source, output) => run(["build", source, "--no-cache", "-o", output], 0)
const invoke = (compiler, source, status) => {
  put("entry.watt", source)
  const errorFile = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", "entry.watt", "-o", "out.wasm"],
      preopens: { "/home": work }, returnOnExit: true, stderr: errorFile,
    })
    const actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("error.log").toString()
    assert.equal(actual, status, error)
    return error
  } finally { closeSync(errorFile) }
}

try {
  put("compiler.watt", original)
  build("compiler.watt", "c1.wasm")
  const ordinary = new WebAssembly.Module(read("c1.wasm"))
  assert.ok(!WebAssembly.Module.exports(ordinary).some(e => e.name.startsWith("__layout_")))
  const end = original.lastIndexOf("\n)")
  assert.ok(end > 0)
  put("layout.watt", original.slice(0, end) + `
    (export "__layout_push" (func $push))
    (export "__layout_pop" (func $pop-any))
    (export "__layout_site" (func $stack-producer))` + original.slice(end))
  build("layout.watt", "layout.wasm")
  const module = new WebAssembly.Module(read("layout.wasm"))
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(module)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const api = new WebAssembly.Instance(module, imports).exports
  const mem = new DataView(api.memory.buffer)
  const tokens = [0, 1048576, 1048592, 3145664, 3145680]
  // The packed operand word uses three spare codes for non-null abstract references.
  const markers = new Map([[32768, 0], [32769, 129], [32770, 255]])
  const types = [1, 2, 123, 124, 128, 130, 251, 252, 253, 254, 256, 4095, 8447, 16383, 32767, ...markers.keys()]
  for (const reserved of [129, 255, 32771, 40964, 41211, 41222, 41225, 41234, -1])
    assert.throws(() => api.__layout_push(0, reserved), WebAssembly.RuntimeError)
  for (const token of tokens) for (const type of types) {
    api.__layout_push(token, type)
    const word = mem.getUint32(4194304, true)
    assert.equal(word, (token ? (token - 1048560) / 16 : 0) * 32768 + (markers.get(type) ?? type))
    assert.equal(api.__layout_site(word), token)
    assert.equal(api.__layout_pop(0), type)
  }
  // Existing type zero is not an operand. It must not consume a slot.
  api.__layout_push(1048576, 0)
  api.__layout_push(1048592, 127)
  assert.equal(api.__layout_pop(0), 127)
  // All original 65536 operand words remain available, including the last
  // word before the section buffers; exercise both its type and provenance.
  for (let i = 0; i < 65536; i++) api.__layout_push(i === 65535 ? 3145664 : 1048576, i === 65535 ? 32767 : 127)
  assert.equal(api.__layout_site(mem.getUint32(4194304 + 65535 * 4, true)), 3145664)
  assert.equal(api.__layout_pop(0), 32767)
  for (let i = 0; i < 65535; i++) assert.equal(api.__layout_pop(0), 127)

  // GC widens the type without overwriting the producer. Reusing the
  // same slot for a narrow value must clear the sidecar's high bit.
  for (const id of [32772, 40963, 41212, 41221, 41226, 41233]) {
    api.__layout_push(3145664, id)
    const word = new DataView(api.memory.buffer).getUint32(4194304, true)
    assert.equal(word & 32767, id & 32767)
    assert.equal(api.__layout_site(word), 3145664)
    assert.equal(api.__layout_pop(0), id)
    api.__layout_push(1048576, 127)
    assert.equal(api.__layout_pop(0), 127)
  }

  invoke(ordinary, "(module (func (export \"main\") (result i32) i32.const 42))", 0)
  const previous = read("out.wasm")
  assert.equal(run(["run", "out.wasm"], 0), "42\n")
  const mismatch = "(module (func $f (param i64)) (func i32.const 5 call $f))"
  const diagnostic = invoke(ordinary, mismatch, 2)
  assert.ok(diagnostic.includes("$f argument 1 expected i64, got i32 near byte " + mismatch.indexOf("i32.const")), diagnostic)
  assert.deepEqual(read("out.wasm"), previous)
  checkLayoutTargets({ cli, work, invoke, read, put, ordinary, output: "out.wasm" })
  const typed = readFileSync(new URL("../tests/typed-references/ordinary.txt", import.meta.url), "utf8").trim().split("\n")
  assert.equal(typed.length, 3)
  for (const [i, source] of typed.entries()) {
    put("out.wasm", "must be replaced")
    invoke(ordinary, source, 0)
    const api = new WebAssembly.Instance(new WebAssembly.Module(read("out.wasm"))).exports
    assert.equal(api.main(), [42, 42, 1][i])
  }
  console.log("PASS 90 stack type/token pairs, 65536 operand slots, C1 scalar output, producer diagnostic, 3 typed calls/locals and GC/relaxed SIMD builds with execution denied")
} finally {
  rmSync(work, { recursive: true, force: true })
}
