// Run either a C3 module under Node 24 WASI or a native WATT CLI.
// node tests/external-layout-qa.mjs path/to/c3.wasm
// node tests/external-layout-qa.mjs path/to/watt
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "../scripts/default-host-env.mjs"

const program = resolve(process.argv[2])
const compiler = program.endsWith(".wasm") ? new WebAssembly.Module(readFileSync(program)) : null
const dir = mkdtempSync(join(tmpdir(), "external-layout-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(dir, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}
const output = join(dir, "out.wasm")
const log = join(dir, "diagnostic")
function build(source, error, file = "layout.watt") {
  writeFileSync(join(dir, file), source)
  const before = error && readFileSync(output)
  const args = ["build", file, "-o", "out.wasm"]
  const fd = openSync(log, "w")
  let status
  try {
    if (compiler) {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", ...args], stderr: fd,
        preopens: { "/home": dir }, returnOnExit: true,
      })
      status = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    } else {
      const result = spawnSync(program, args, {
        cwd: dir, stdio: ["inherit", "inherit", fd], env: defaultHostEnv, timeout: 60000,
      })
      if (result.error) throw result.error
      status = result.status
    }
  } finally {
    closeSync(fd)
  }
  const diagnostic = readFileSync(log, "utf8")
  assert.equal(status, error ? 2 : 0, diagnostic || source.slice(0, 320))
  if (error) {
    assert.match(diagnostic, error)
    const position = diagnostic.match(/near byte (\d+)/)
    assert.ok(position, diagnostic)
    assert.ok(diagnostic.includes(file), diagnostic)
    assert.doesNotMatch(diagnostic, /panicked|wasm backtrace|trapped/i)
    assert.deepEqual(readFileSync(output), before)
    return Number(position[1])
  }
  return readFileSync(output)
}

// The first i32 leaves four bytes of padding. Both layouts end with 32
// bytes after the mask. Only the natural record needs to name that tail.
const words = (name, count) => Array.from({ length: count }, (_, i) =>
  `(field $${name}${i} i64)`).join(" ")
const natural = `(record $Coast (field $id i32) ${words("a", 58)}
  (field $bores i64) ${words("b", 4)})`
const field = "offset=(offsetof $Coast $bores)"
const borrow = `
  (func (export "checked") (param $offset i32) (result i64)
    (with-object $sites $Coast 128 1024 (result i64)
      (record.get $Coast $bores (object.addr $sites (local.get $offset)))))`
function probe(layout, extra = "") {
  return `(module
  ;; UTF-8 ▸ host owns one memory page. The two borrowed sites occupy [128,1152).
  (memory (export "memory") 1)
  ${layout}
  (func (export "size") (result i32) (sizeof $Coast))
  (func (export "alignment") (result i32) (alignof $Coast))
  (func (export "offset") (result i32) (offsetof $Coast $bores))
  (func (export "get") (param $p i32) (result i64)
    (i64.load ${field} (local.get $p)))
  (func (export "put") (param $p i32) (param $v i64)
    local.get $p local.get $v i64.store ${field})${extra})
`
}
const raw = probe("").replaceAll(field, "offset=472")
  .replace("(sizeof $Coast)", "i32.const 512")
  .replace("(alignof $Coast)", "i32.const 8")
  .replace("(offsetof $Coast $bores)", "i32.const 472")

// Inspect each body, including its local declarations. A matching byte
// sequence elsewhere (for example in a data segment) is insufficient.
function bodies(bytes) {
  let pos = 8
  function uint() {
    let n = 0
    for (let shift = 0; shift <= 28; shift += 7) {
      const b = bytes[pos++]
      n |= (b & 127) << shift
      if (b < 128) return n
    }
    assert.fail("Invalid section length")
  }
  while (pos < bytes.length) {
    const id = bytes[pos++]
    const len = uint()
    if (id === 10) {
      return Array.from({ length: uint() }, () => {
        const length = uint()
        const body = bytes.subarray(pos, pos + length)
        pos += length
        return body.toString("hex")
      })
    }
    pos += len
  }
  assert.fail("Missing code section")
}

function exercise(bytes, checked) {
  const api = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
  assert.deepEqual([api.size(), api.alignment(), api.offset()], [512, 8, 472])
  const code = bodies(bytes)
  assert.equal(code.length, checked ? 6 : 5)
  assert.equal(code[3], "0020002903d8030b")
  assert.equal(code[4], "00200020013703d8030b")
  const memory = new Uint8Array(api.memory.buffer)
  const expected = memory.slice()
  const value = -0x789abcdef012345n
  for (const base of [1, 640, 65056]) {
    api.put(base, value)
    new DataView(expected.buffer).setBigInt64(base + 472, value, true)
    assert.deepEqual(memory, expected)
    assert.equal(api.get(base), value)
  }
  for (const base of [-472, 65057]) {
    assert.throws(() => api.get(base), WebAssembly.RuntimeError)
    assert.throws(() => api.put(base, 0n), WebAssembly.RuntimeError)
  }
  if (checked) {
    assert.equal(code[5].slice(0, 6), "01017f") // exactly one private i32
    assert.equal(api.checked(512), value)
    // The mask still fits at offset 513. The enclosing record no longer fits.
    assert.equal(api.get(128 + 513), new DataView(expected.buffer).getBigInt64(128 + 513 + 472, true))
    for (const offset of [513, -1, -128]) {
      assert.throws(() => api.checked(offset), WebAssembly.RuntimeError)
    }
  }
  assert.deepEqual(memory, expected)
}

const layout = "(record $Coast (size 512) (field $bores i64 offset=472))"
const at = (offset, size = 512) => `(record $Coast (size ${size}) (field $bores i64 offset=${offset}))`
const withTail = suffix => layout.slice(0, -1) + " " + suffix + ")"
const readonly = layout.replace("i64", "(readonly i64)")

try {
  const bytes = build(probe(layout))
  exercise(bytes, false)
  assert.deepEqual(bytes, build(probe(natural)))
  const control = build(raw, null, "control.wat")
  // The native raw-WAT encoder uses shorter section lengths than C3.
  assert.deepEqual(bodies(bytes), bodies(control))
  if (compiler) assert.deepEqual(bytes, control)

  const checked = build(probe(layout, borrow))
  exercise(checked, true)
  assert.deepEqual(checked, build(probe(natural, borrow)))
  // An adjacent field and an aligned read-only field ending exactly at 512.
  const adjacent = withTail("(field $next i32 offset=480) (field $end (readonly i64) offset=504)")
  assert.deepEqual(bytes, build(probe(adjacent)))
  assert.deepEqual(bytes, build(probe(readonly).replace("i64.store " + field, "i64.store offset=472")))

  // Largest representable eight-byte-aligned end. Only layout constants
  // and a memory immediate are emitted, so the instance still owns one page.
  const high = build(probe(at(4294967280, 4294967288)))
  const api = new WebAssembly.Instance(new WebAssembly.Module(high)).exports
  assert.deepEqual([api.size() >>> 0, api.alignment(), api.offset() >>> 0], [4294967288, 8, 4294967280])
  assert.equal(api.memory.buffer.byteLength, 65536)
  assert.throws(() => api.get(16), WebAssembly.RuntimeError)

  // Check exact UTF-8 token starts, including the second of two fields.
  for (const [bad, reason, token] of [
    [withTail("(field $overlap i32 offset=476)"), "RECORD_OVERLAP", "offset=476"],
    [withTail("(field $earlier i32 offset=4)"), "RECORD_OVERLAP", "offset=4)"],
    [withTail("(field $implicit i32)"), "RECORD_OFFSET", "))"],
    [at(476), "RECORD_ALIGNMENT", "offset=476"],
    [at(472, 508), "RECORD_ALIGNMENT", "508"],
    [at(512), "RECORD_SIZE", "offset=512"],
    [at(4294967288, 4294967288), "RECORD_SIZE", "offset=4294967288"],
    [layout.replace("record", "interface"), "RECORD_LAYOUT", "(size 512)"],
    [layout.replace("offset=472", "offset="), "RECORD_OFFSET", "offset="],
  ]) {
    const source = probe(bad)
    const actual = build(source, new RegExp(reason + ": "))
    const index = source.indexOf(token)
    assert.ok(index >= 0)
    assert.equal(actual, Buffer.byteLength(source.slice(0, index)), bad)
  }
  for (const bad of [
    at(4294967296), at(0, 4294967296), at(-8), at(0, -8),
    layout.replace("offset=472", "offset=472 offset=480"),
    layout.replace(" (size 512)", ""),
    layout.replace("(size 512)", "(size 512) (size 512)"),
  ]) build(probe(bad), /invalid or unsupported source/)

  // A size header is not a field. Look through it when checking both
  // interface implementations and constrained specializations.
  // Check the whole diagnostic prefix. Neighboring error strings share
  // the compiler data segment and must retain their own terminators.
  const requires = "(interface $Mask (field $bores i64))"
  const conforms = "(implements $Mask $Coast)"
  assert.deepEqual(bytes, build(probe([requires, layout, conforms].join(" "))))
  const wrong = layout.replace("i64", "f64")
  build(probe([requires, wrong, conforms].join(" ")), /INTERFACE_MISMATCH: layout\.watt/)
  const generic = "(generic $g (param $T $Mask) (func $g)) (specialize $bad $g $Coast)"
  build(probe([requires, wrong, generic].join(" ")), /UNSATISFIED_CONSTRAINT: layout\.watt/)
  build(probe(readonly), /READONLY_WRITE/)
  build(probe(layout.replace("i64", "f64")), /TYPE_MISMATCH/)
  build(probe(layout, borrow.replace("1024", "511")), /OBJECT_BOUNDS/)
  build(probe(layout, borrow.replace("(object.addr $sites (local.get $offset))",
    "(object.at $sites 513)")), /OBJECT_BOUNDS/)
  console.log("PASS external layout, exact memory operands, checked borrow and rejected layouts")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
