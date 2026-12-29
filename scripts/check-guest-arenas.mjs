// Node 24, trusted uninstrumented C1 and C3. No WATT CLI or build cache.
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"

const paths = process.argv.slice(2)
assert.equal(paths.length, 2, "Supply the C1 and C3 compiler paths in that order")
const capped = process.execArgv.includes("--wasm-max-mem-pages=211")
const capacity = "compiler: capacity exceeded\n"
const hintName = "metadata.code.branch_hint"
const sha = bytes => createHash("sha256").update(bytes).digest("hex")
const baseline = new Map()
const root = mkdtempSync(join(tmpdir(), "watt-guest-arenas-"))
const cleanup = () => rmSync(root, { recursive: true, force: true })
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    cleanup()
    process.kill(process.pid, signal)
  })
}

// Accept the five-byte section and function sizes patched by the guests.
// Validate the full module before inspecting any individual sections.
function vector(bytes, id) {
  let pos = 8
  function u32() {
    let n = 0
    for (let shift = 0; shift <= 28; shift += 7) {
      const b = bytes.readUInt8(pos++)
      n += (b & 127) * 2 ** shift
      if (b < 128) return n
    }
    assert.fail("Invalid u32")
  }
  while (pos < bytes.length) {
    const section = bytes.readUInt8(pos++)
    const length = u32()
    const end = pos + length
    if (section === id) return { count: u32(), u32, rest: () => bytes.subarray(pos, end) }
    pos = end
  }
  assert.fail("Missing section " + id)
}

// Use one raw function row. The locals vector costs one byte and each
// i32.const 0 / if / end costs five. Check the actual code separately.
function hints(count) {
  const data = [1, 0]
  function uleb(n) {
    while (n >= 128) {
      data.push((n & 127) | 128)
      n >>>= 7
    }
    data.push(n)
  }
  uleb(count)
  for (let i = 0; i < count; ++i) {
    uleb(3 + 5 * i)
    data.push(1, i % 2)
  }
  const escaped = data.map(b => "\\" + b.toString(16).padStart(2, "0")).join("")
  const source = `(module (@custom "${hintName}" (before code) "${escaped}") (func ${"i32.const 0 if end ".repeat(count)}))`
  assert.ok(Buffer.byteLength(source) < 983040)
  return { source, payload: Buffer.from(data) }
}

function exercise(stage, binary) {
  const compiler = new WebAssembly.Module(binary)
  const work = join(root, stage)
  mkdirSync(work)
  const input = join(work, "in.wat")
  const output = join(work, "out.wasm")
  const log = join(root, "stderr")
  const out = join(root, "stdout")
  console.log(stage, sha(binary), process.version, capped ? "211-page ceiling" : "ordinary")

  function build(label, source, growth, error = "") {
    const previous = error && readFileSync(output)
    writeFileSync(input, source)
    const stdout = openSync(out, "w")
    const stderr = openSync(log, "w")
    let status, pages
    try {
      const wasi = new WASI({ version: "preview1", args: ["compiler", "build", "in.wat", "-o", "out.wasm"],
        preopens: { "/home": work }, returnOnExit: true, stdout, stderr })
      const instance = new WebAssembly.Instance(compiler, wasi.getImportObject())
      const memory = instance.exports.memory
      assert.equal(memory.buffer.byteLength, 210 * 65536)
      status = wasi.start(instance)
      pages = memory.buffer.byteLength / 65536
    } finally {
      closeSync(stderr)
      closeSync(stdout)
    }
    const message = readFileSync(log, "utf8")
    assert.equal(status, error ? 2 : 0, label + "\n" + message)
    assert.equal(message, error)
    assert.equal(readFileSync(out).length, 0)
    assert.equal(readFileSync(input, "utf8"), source)
    assert.equal(pages, 210 + growth)
    const bytes = readFileSync(output)
    if (error) assert.deepEqual(bytes, previous)
    else assert.ok(WebAssembly.validate(bytes))
    if (stage === "C1") baseline.set(label, bytes)
    else assert.deepEqual(bytes, baseline.get(label), label)
    console.log(stage, label, status, pages, sha(source), sha(bytes))
    return bytes
  }

  if (!capped) {
    // Dropping only the declared type frees the slot for the final tag.
    for (const [types, tags] of [[1, 4094], [1, 4095], [1, 4096], [0, 4096]]) {
      const source = "(module " + "(type (func))".repeat(types) + "(tag)".repeat(tags) + ")"
      const error = types + tags > 4096 ? capacity : ""
      const bytes = build(`${types}+${tags}`, source, 0, error)
      if (!error) assert.equal(vector(bytes, 13).count, tags)
    }
  }

  for (const count of capped ? [16382, 16383, 1] : [16381, 16382, 16383]) {
    const { source, payload } = hints(count)
    const denied = capped && count === 16383
    const bytes = build("sites=" + count, source, !capped && count === 16383 ? 2 : 1, denied ? capacity : "")
    if (denied) continue
    const sections = WebAssembly.Module.customSections(new WebAssembly.Module(bytes), hintName)
    assert.equal(sections.length, 1)
    assert.deepEqual(Buffer.from(sections[0]), payload)
    const code = vector(bytes, 10)
    assert.equal(code.count, 1)
    assert.equal(code.u32(), 2 + count * 5)
    const body = Buffer.alloc(count * 5, Buffer.from([0x41, 0, 0x04, 0x40, 0x0b]))
    assert.deepEqual(code.rest(), Buffer.concat([Buffer.from([0]), body, Buffer.from([0x0b])]))
  }
}

try {
  const [first, third] = paths.map(path => readFileSync(path))
  assert.notEqual(sha(first), sha(third), "Supply distinct C1 and C3 binaries")
  exercise("C1", first)
  exercise("C3", third)
  console.log("PASS", baseline.size, "matching pairs")
} finally {
  cleanup()
}
