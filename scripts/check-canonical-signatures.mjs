// WATT=absolute-reviewed-cli node scripts/check-canonical-signatures.mjs PRIOR_COMPILER_SOURCE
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
const work = mkdtempSync(join(tmpdir(), "watt-canonical-types-"))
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
    assert.equal(instance.exports.memory.buffer.byteLength, 210 * 65536, "ordinary compiler must not allocate typed arenas")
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
    (export "__layout_ref" (func $canonical-reference))
    (export "__layout_record" (func $canonical-record))
    (export "__layout_count" (global $canonical-count))
    (export "__layout_store" (func $store-wide-type))
    (export "__layout_get" (func $param-type))
    (export "__layout_push" (func $push))
    (export "__layout_pop" (func $pop-any))
    (export "__layout_site" (func $stack-producer))` + current.slice(end))
  const mod = build("layout.watt", "layout.wasm")
  const imports = Object.create(null)
  for (const { module: ns, name, kind } of WebAssembly.Module.imports(mod)) {
    assert.equal(kind, "function")
    ;(imports[ns] ||= Object.create(null))[name] = () => { throw Error("Unexpected host call: " + name) }
  }
  const api = new WebAssembly.Instance(mod, imports).exports
  const memory = () => new Uint8Array(api.memory.buffer)
  const view = () => new DataView(api.memory.buffer)
  const a = 3276800, b = 7800000
  assert.equal(memory().length, 210 * 65536)
  const simple = [0, 1, 127]
  memory().set(simple, a); memory().set(simple, b)
  assert.equal(api.__layout_ref(a, 0), 256)
  assert.equal(api.__layout_ref(b, 1), 257)
  assert.equal(api.__layout_count.value, 1)
  const record = api.__layout_record(0)
  const saved = Array.from(memory().subarray(record, record + 14))
  // Slot reuse (as in type-only rollback) must never alter owned identity.
  memory().set([0, 1, 126], a)
  assert.equal(api.__layout_ref(a, 0), 258)
  assert.deepEqual(Array.from(memory().subarray(record, record + 14)), saved)
  assert.equal(api.__layout_ref(b, 0), 256)
  memory().set([0, 1, 128], a)
  const vector = api.__layout_ref(a, 0)
  assert.equal(view().getUint16(api.__layout_record((vector - 256) / 2) + 12, true), 123)

  // A concrete target is structural and includes nullability.
  memory().set([1, 127, 1, 127], a)
  api.__layout_store(a + 1, 256)
  const nonnull = api.__layout_ref(a, 0)
  api.__layout_store(a + 1, 257)
  const nullable = api.__layout_ref(a, 0)
  assert.notEqual(nonnull, nullable)
  api.__layout_store(a + 1, 256)
  assert.equal(api.__layout_ref(a, 1), nonnull + 1)
  const before = api.__layout_count.value
  api.__layout_store(a + 1, 32767)
  assert.throws(() => api.__layout_ref(a, 0), WebAssembly.RuntimeError)
  assert.equal(api.__layout_count.value, before)
  assert.throws(() => api.__layout_ref(b, 2), WebAssembly.RuntimeError)
  assert.equal(api.__layout_count.value, before)

  // More than 8192 distinct function/declaration combinations are
  // representable with both nullabilities. The hash table must compare
  // collisions and return the same stable IDs after slot reuse.
  const signature = n => [7, ...Array.from({ length: 7 }, (_, i) => 124 + ((n >> (2*i)) & 3)), 0]
  for (let i = 0; i < 8192; i++) {
    memory().set(signature(i), a)
    assert.equal(api.__layout_ref(a, 0), 256 + 2 * (before + i))
  }
  for (let i = 0; i < 8192; i++) {
    memory().set(signature(i), b)
    assert.equal(api.__layout_ref(b, 1), 257 + 2 * (before + i))
  }
  assert.equal(api.__layout_count.value, before + 8192)
  const high = 257 + 2 * (before + 8191)
  assert.ok(high > 16383)
  assert.ok(memory().length <= 16 * 1024 * 1024)
  api.__layout_store(a + 1, high)
  assert.equal(api.__layout_get(a, 0), high)
  const tokens = [0, 1048576, 1048592, 3145664, 3145680]
  for (const token of tokens) for (const id of [1, 127, 252, 16383, high, 32767]) {
    api.__layout_push(token, id)
    const word = view().getUint32(4194304, true)
    assert.equal(word, (token ? (token - 1048560) / 16 : 0) * 32768 + id)
    assert.equal(api.__layout_site(word), token)
    assert.equal(api.__layout_pop(0), id)
  }
  for (let i = 0; i < 65536; i++) api.__layout_push(i === 65535 ? 3145664 : 1048576, i === 65535 ? high : 127)
  assert.equal(api.__layout_site(view().getUint32(4194304 + 65535 * 4, true)), 3145664)
  assert.equal(api.__layout_pop(0), high)
  for (let i = 0; i < 65535; i++) assert.equal(api.__layout_pop(0), 127)

  const scalar = '(module (func (export "main") (result i32) i32.const 42))'
  invoke(old, scalar, 0, "old-output.wasm"); invoke(ordinary, scalar, 0, "new-output.wasm")
  assert.deepEqual(read("old-output.wasm"), read("new-output.wasm"))
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(read("new-output.wasm"))).exports.main(), 42)
  const previous = read("new-output.wasm")
  const invalid = "(module (func $f (param i64)) (func i32.const 5 call $f))"
  assert.equal(invoke(old, invalid, 2, "old-output.wasm"), invoke(ordinary, invalid, 2, "new-output.wasm"))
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
  console.log("PASS immutable canonical records, structural reuse/nullability, 8192 distinct+repeated identities, 15-bit stack, all65536 slots, scalar byte/diagnostic parity and GC/relaxed SIMD products")
} finally {
  rmSync(work, { recursive: true, force: true })
}
