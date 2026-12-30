// WATT=absolute-reviewed-cli node scripts/check-canonical-type-emission.mjs PRIOR_COMPILER_SOURCE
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
const work = mkdtempSync(join(tmpdir(), "watt-canonical-emission-"))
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
function invoke(compiler, source, status, output) {
  put("entry.watt", source)
  const fd = openSync(join(work, "error.log"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", "entry.watt", "-o", output],
      preopens: { "/home": work }, returnOnExit: true, stderr: fd,
    })
    const instance = new WebAssembly.Instance(compiler, wasi.getImportObject())
    assert.equal(wasi.start(instance), status, read("error.log").toString())
    assert.equal(instance.exports.memory.buffer.byteLength, 210 * 65536)
    return read("error.log").toString()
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
    (export "__layout_ref" (func $canonical-reference))
    (export "__layout_store" (func $store-wide-type))
    (export "__layout_emit" (func $canonical-emit))
    (export "__layout_map" (func $canonical-mapped))
    (export "__layout_rollback" (func $canonical-rollback-map))
    (export "__layout_types" (func $types))
    (export "__layout_count" (func $count))` + current.slice(end))
  const mod = build("layout.watt", "layout.wasm")
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(mod)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const api = new WebAssembly.Instance(mod, imports).exports
  const memory = () => new Uint8Array(api.memory.buffer)
  const view = () => new DataView(api.memory.buffer)
  const a = 3276800
  const typeBase = 4456448, desc = 16392
  const output = () => [...memory().subarray(typeBase, view().getUint32(desc, true))]
  api.__layout_reset()
  memory().set([0, 1, 127], a)
  const base = (api.__layout_ref(a, 0) - 256) / 2
  memory().set([0, 1, 126], a)
  const unused = (api.__layout_ref(a, 0) - 256) / 2
  memory().set([1, 127, 1, 127], a)
  api.__layout_store(a + 1, 256 + 2 * base)
  api.__layout_store(a + 3, 257 + 2 * base)
  const nested = (api.__layout_ref(a, 0) - 256) / 2
  assert.equal(api.__layout_emit(nested), 1)
  assert.equal(api.__layout_map(base), 1)
  assert.equal(api.__layout_map(unused), 0)
  assert.equal(api.__layout_map(nested), 2)
  assert.deepEqual(output(), [96, 0, 1, 127, 96, 1, 100, 0, 1, 99, 0])
  assert.equal(api.__layout_emit(nested), 1)
  assert.equal(api.__layout_count(1), 2)

  // Simulate the compiler's real type-only descriptor rollback and then
  // reuse its old output index. The surviving earlier mapping is exact.
  api.__layout_reset()
  assert.equal(api.__layout_emit(base), 0)
  const cursor = view().getUint32(desc, true), count = view().getUint32(desc + 4, true)
  assert.equal(api.__layout_emit(nested), 1)
  view().setUint32(desc, cursor, true); view().setUint32(desc + 4, count, true)
  api.__layout_rollback(count)
  assert.equal(api.__layout_map(base), 1)
  assert.equal(api.__layout_map(nested), 0)
  memory().set([0, 1, 126], a)
  assert.equal(api.__layout_types(a), 1)
  assert.equal(api.__layout_emit(nested), 2)
  assert.deepEqual(output(), [96, 0, 1, 127, 96, 0, 1, 126, 96, 1, 100, 0, 1, 99, 0])

  // Signed heap-type LEBs cross 64 while the canonical identity does not.
  api.__layout_reset()
  memory().set([0, 1, 126], a)
  for (let i = 0; i < 65; i++) assert.equal(api.__layout_types(a), i)
  assert.equal(api.__layout_emit(nested), 66)
  assert.equal(api.__layout_map(base), 66)
  assert.deepEqual(output().slice(-9), [96, 1, 100, 193, 0, 1, 99, 193, 0])

  // Normal signature emission pre-emits dependencies, and returns only
  // the containing type's actual index. No nested type bytes are inserted
  // inside the containing type.
  api.__layout_reset()
  memory().set([1, 127, 1, 127], a)
  api.__layout_store(a + 1, 256 + 2 * base)
  api.__layout_store(a + 3, 257 + 2 * nested)
  assert.equal(api.__layout_types(a), 2)
  assert.deepEqual(output(), [96, 0, 1, 127, 96, 1, 100, 0, 1, 99, 0, 96, 1, 100, 0, 1, 99, 1])

  // Long acyclic chain: iterative dependency emission uses real heap
  // indices, leaves unrelated identities absent and never recurses.
  let target = base
  for (let i = 0; i < 130; i++) {
    memory().set([1, 127, 0], a)
    api.__layout_store(a + 1, 256 + 2 * target)
    target = (api.__layout_ref(a, 0) - 256) / 2
  }
  api.__layout_reset()
  assert.equal(api.__layout_emit(target), 130)
  assert.equal(api.__layout_count(1), 131)
  assert.equal(api.__layout_map(unused), 0)
  assert.deepEqual(output().slice(-6), [96, 1, 100, 129, 1, 0])
  // Finish by validating the complete standalone emitted type section.
  const typeBody = Uint8Array.from(output())
  const uleb = n => { const out = []; do { const b=n&127; n >>>= 7; out.push(b|(n?128:0)) } while(n); return out }
  const body = [...uleb(131), ...typeBody]
  const binary = Uint8Array.from([0,97,115,109,1,0,0,0,1,...uleb(body.length),...body])
  assert.ok(WebAssembly.validate(binary), "typed emitted type section must validate")

  const scalar = '(module (func (export "main") (result i32) i32.const 42))'
  invoke(old, scalar, 0, "old-output.wasm"); invoke(ordinary, scalar, 0, "new-output.wasm")
  assert.deepEqual(read("old-output.wasm"), read("new-output.wasm"))
  const previous = read("new-output.wasm")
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
  console.log("PASS canonical dependency-only emission, stable index reuse/reset/rollback, signed heap LEBs, validated 130-deep typed chain, ordinary C1 parity and GC/relaxed SIMD products")
} finally {
  rmSync(work, { recursive: true, force: true })
}
