// node tests/profile-branch-hints.mjs path/to/measure.wasm
// Uses Node 24 and wasm-objdump. No compiler under test creates the inputs.
import assert from "node:assert/strict"
import { mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { after, test } from "node:test"
import { inspectHints, sections } from "./branch-hint-offsets.mjs"

const driver = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(process.argv[2]))).exports
const arena = Buffer.from(driver.memory.buffer)
const output = 2097152
const scratch = mkdtempSync(join(tmpdir(), "watt-profile-branches-"))
const cleanup = () => rmSync(scratch, { recursive: true, force: true })
after(cleanup)
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    cleanup()
    process.kill(process.pid, signal)
  })
}

const leb = n => n < 128 ? [n] : [128 | (n & 127), ...leb(n >>> 7)]
const sized = bytes => [...leb(bytes.length), ...bytes]
const name = text => sized(Buffer.from(text))
const section = (id, bytes) => [id, ...sized(bytes)]
const custom = (kind, bytes) => section(0, [...name(kind), ...bytes])
const hint = "metadata.code.branch_hint"
const indexed = leb(128)
const count = leb(129)
const pad = [0x81, 0x80, 0x80, 0x80, 0]
const hints = [3, 0, 0, 127, 2, 11, ...pad, 0, 20, 1, 1, ...indexed, 1, 26, 1, 0]
const opaque = custom("watt.tests.v1", [0, 255, 7])

// Function 127 is the classify fixture. Its immediates at 4 and 14 look
// like if and br_if. The trace import widens the call in route by one byte.
const grow = [0, 0x41, 0, 0x40, 0, 0x1a, 0x0b]
const classify = [1, 1, 0x7f, 0x41, 4, 0x21, 1, 2, 0x40, 0x20, 0, 0x0d, 0,
  0x41, 13, 0x21, 1, 0x0b, 0x20, 0, 4, 0x7f, 0x20, 1, 5, 0x20, 1, 0x41, 29, 0x6a, 0x0b, 0x0b]
const route = [0, 0x10, 0, ...Array(16).fill(1), 0x20, 0, 0x10, 127, 0x41, 42,
  0x46, 4, 0x7f, 0x41, 17, 5, 0x41, 23, 0x0b, 0x0b]
const code = section(10, [...count, ...sized(grow), ...Array(126).fill([2, 0, 0x0b]).flat(),
  ...sized(classify), ...sized(route)])

function fixture(payload = hints, place = "code", kind = hint) {
  const record = custom(kind, payload)
  return Buffer.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...custom(hint + "\0", [255]),
    ...(place === "early" || place === "twice" ? record : []),
    ...section(1, [2, 0x60, 0, 0, 0x60, 1, 0x7f, 1, 0x7f]),
    ...section(3, [...count, ...Array(127).fill(0), 1, 1]),
    ...section(5, [1, 0, 1]),
    ...opaque,
    ...section(7, [1, ...name("route"), 0, ...indexed]),
    ...custom("metadata.code.vendor", [128, 0, 255]),
    ...(place === "code" || place === "twice" ? record : []),
    ...custom("watt.tests.v1", [1, 0, 255]),
    ...code,
    ...(place === "late" ? record : []),
    ...custom("λ\0💰", [255, 0, 192, 175])
  ])
}

function expectedSites(input) {
  const rows = []
  function add(index, body, offsets) {
    const start = input.indexOf(Buffer.from(body))
    assert.ok(start > 0)
    for (const offset of offsets) rows.push([index, start + offset, rows.length + Number(rows.length >= 2),
      Number(index === 0 && offset === 3)])
  }
  add(0, grow, [1, 3, 5])
  add(127, classify, [3, 5, 7, 9, 11, 13, 15, 18, 20, 22, 25, 27, 29])
  add(128, route, [1, ...Array.from({ length: 16 }, (_, i) => i + 3), 19, 21, 23, 25, 26, 28, 31])
  return rows
}

function rewrite(mode, input) {
  input.copy(arena)
  const length = driver[mode](input.length)
  const copy = Buffer.from(arena.subarray(output, output + length))
  assert.deepEqual(arena.subarray(0, input.length), input)
  const sites = expectedSites(input)
  assert.equal(arena.readUInt32LE(4001200), sites.length)
  assert.equal(arena.readUInt32LE(4001208), sites.length + 1)
  for (const [i, expected] of sites.entries()) {
    assert.deepEqual([0, 4, 8, 12].map(n => arena.readUInt32LE(1048576 + 16 * i + n)), expected)
  }
  // The trace import and counter globals are new. Every opaque record
  // must still occupy its place among the original sections, byte for byte.
  const layout = bytes => [...sections(bytes)].filter(s => s.id !== 2 && s.id !== 6)
    .map(s => s.id || (s.name === hint ? hint : s.raw))
  assert.deepEqual(layout(copy), layout(input))
  return copy
}

for (const mode of ["instrument", "trace"]) {
  const trace = mode === "trace"
  test(mode + " remaps both branch forms and preserves original site IDs", () => {
    for (const place of ["early", "code"]) {
      const input = fixture(hints, place)
      assert.deepEqual(inspectHints(input, scratch).rows,
        [[127, 11, "br_if", 0], [127, 20, "if", 1], [128, 26, "if", 0]])
      const copy = rewrite(mode, input)
      const { rows } = inspectHints(copy, scratch)
      // Each counter update costs seven bytes. A tick costs six. The two
      // suspended calls in route add two more ticks and one wider index.
      assert.deepEqual(rows, trace
        ? [[128, 41, "br_if", 0], [128, 74, "if", 1], [129, 171, "if", 0]]
        : [[127, 46, "br_if", 0], [127, 83, "if", 1], [128, 180, "if", 0]])
      const metadata = [...sections(copy)].find(s => s.name === hint).payload
      assert.deepEqual([...metadata.subarray(0, 3)], [3, Number(trace), 0])
      const events = []
      const app = new WebAssembly.Instance(new WebAssembly.Module(copy), { watt: { tick: id => events.push(id) } })
      assert.deepEqual([0, 1, -1].map(n => app.exports.route(n)), [17, 23, 23])
      assert.equal(events.length > 0, trace)
      if (!trace) {
        const pages = Object.keys(app.exports).filter(k => k.startsWith("__watt_pages_"))
        assert.deepEqual(pages, ["__watt_pages_" + expectedSites(input)[1][1]])
      }
      // A same-size name change keeps source addresses unchanged.
      const other = rewrite(mode, fixture(hints, place, "metadata.code.branch_Hint"))
      const core = bytes => [...sections(bytes)].filter(s => s.id).map(s => s.raw)
      assert.deepEqual(core(other), core(copy))
    }
    const empty = rewrite(mode, fixture([0]))
    assert.deepEqual([...sections(empty)].find(s => s.name === hint).payload, Buffer.from([0]))
  })

  test(mode + " rejects damaged hints before writing a copy and recovers", () => {
    const site = offset => [1, 127, 1, offset, 1, 1]
    const bad = [
      [], [0, 0], [1, 127], [1, 127, 1, 11, 1], [1, 127, 1, 11, 2, 0, 1],
      [1, 127, 1, 11, 1, 2], [1, 127, 1, 11, 129, 128, 128, 128, 16, 0],
      [1, ...leb(129), 0], [2, 0, 0, 0, 0], [2, 127, 0, 0, 0],
      [1, 127, 2, 11, 1, 1, 11, 1, 0], [1, 127, 2, 20, 1, 1, 11, 1, 0],
      ...[0, 3, 4, 14, 17, 32, 127].map(site)
    ]
    const saved = rewrite(mode, fixture())
    for (const input of [...bad.map(row => fixture(row)), fixture(hints, "twice"), fixture(hints, "late")]) {
      input.copy(arena)
      assert.throws(() => driver[mode](input.length), WebAssembly.RuntimeError)
      assert.deepEqual(arena.subarray(0, input.length), input)
      assert.deepEqual(arena.subarray(output, output + saved.length), saved)
      assert.deepEqual(arena.subarray(4001200, 4001212), Buffer.alloc(12))
    }
    assert.deepEqual(rewrite(mode, fixture()), saved)
  })
}
