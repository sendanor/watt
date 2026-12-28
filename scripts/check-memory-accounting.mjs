// Isolated WATT-063 accounting checks. Only the optional profile checks
// instantiate the trusted measurement driver. No WATT grants are changed.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"

const [mode = "--reference", path, ...extra] = process.argv.slice(2)
assert.ok(!extra.length && (mode === "--reference" ? !path : path && ["--baseline", "--candidate"].includes(mode)),
  "Expected --reference, --baseline MEASURE.wasm or --candidate MEASURE.wasm")
const page = 65536n
const digest = data => createHash("sha256").update(data).digest("hex")
const instance = (bytes, imports) => new WebAssembly.Instance(new WebAssembly.Module(bytes), imports).exports

function wabt(command, args, input) {
  const result = spawnSync(command, args, { input, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, result.stderr.toString())
  return result.stdout
}

function assemble(name, zero = false) {
  const file = new URL("../tests/multi-memory/accounting/" + name + ".wat.txt", import.meta.url)
  let text = readFileSync(file, "utf8")
  if (zero) {
    // Change only the selected immediate. Keep both declarations and data.
    text = text.replaceAll(" 1 offset=131", " 0 offset=131").replace("memory.grow 1", "memory.grow 0")
  }
  const bytes = wabt("wat2wasm", ["--enable-multi-memory", "-", "-o", "-"], text)
  assert.ok(WebAssembly.validate(bytes))
  console.log(name, zero ? "control" : "original", digest(text), digest(bytes))
  return bytes
}

// Count memory objects, never export names, imported slots or buffer views.
// A successful grow can replace a buffer while preserving its memory object.
function allocated(memories) {
  let total = 0n
  for (const memory of new Set(memories)) total += BigInt(memory.buffer.byteLength)
  return total
}

function unchanged(memories, invoke, expected) {
  const snapshot = () => memories.map(m => [m.buffer.byteLength, digest(new Uint8Array(m.buffer))])
  const before = snapshot()
  assert.equal(invoke(), expected)
  assert.deepEqual(snapshot(), before)
}

function aliases(bytes, sharedBinding) {
  const fresh = () => new WebAssembly.Memory({ initial: 1, maximum: 2 })
  const left = fresh()
  const right = sharedBinding ? left : fresh()
  const e = instance(bytes, { host: { left, right } })
  assert.equal(e.left, left)
  assert.equal(e.right, right)
  assert.equal(e.again, right)
  const memories = [e.left, e.right, e.again]
  const before = allocated(memories)
  assert.equal(before, sharedBinding ? page : 2n * page)
  assert.equal(e.write(), sharedBinding ? 42 : 17)
  assert.equal(new Uint8Array(right.buffer)[5], 42)
  unchanged(memories, () => e.growRight(0), 1)
  unchanged(memories, () => e.growRight(2), -1)

  // A two-page aggregate would admit this request only for aliased imports.
  // V8 is deliberately unrestricted here. Both actual requests must succeed.
  assert.equal(before + page <= 2n * page, sharedBinding)
  assert.equal(e.growRight(1), 1)
  assert.equal(allocated(memories), before + page)
  assert.equal(new Uint8Array(right.buffer)[5], 42)
  assert.equal(new Uint8Array(right.buffer)[65536], 0)
  unchanged(memories, () => e.growRight(1), -1)
  if (sharedBinding) unchanged(memories, e.growLeft, -1)
  else assert.equal(e.growLeft(), 1)
  assert.equal(allocated(memories), sharedBinding ? 2n * page : 4n * page)
}

function invoke(e, grow, zero, sample = () => {}) {
  if (!grow) {
    const value = zero ? 17 : 42
    assert.deepEqual([e.scalar(), e.vector(), e.lane()], [value, value, value])
    return
  }
  assert.equal(e.main(), 1)
  assert.equal(e.left.buffer.byteLength, zero ? 131072 : 65536)
  assert.equal(e.right.buffer.byteLength, zero ? 65536 : 131072)
  sample()
  unchanged([e.left, e.right], e.main, -1)
  sample()
}

// WABT reports absolute opcode offsets. These straight-line functions have
// no structural markers except their final end, which receives no counter.
function offsets(bytes) {
  const text = wabt("wasm-objdump", ["-d", "-"], bytes).toString()
  const sites = []
  let fn
  for (const line of text.split("\n")) {
    const header = /func\[(\d+)\]/.exec(line)
    if (header) fn = Number(header[1])
    const op = /^ +([0-9a-f]+):.*\| (\S+)/.exec(line)
    if (op && op[2] !== "end") sites.push([fn, parseInt(op[1], 16)])
  }
  return sites
}

// Read the measure.watt probe directory and the rewritten binary directly.
// These tests intentionally bypass C0's current rejection of two memories.
function rewrite(meter, method, bytes, expected, grow, zero) {
  const data = new Uint8Array(meter.memory.buffer)
  const view = new DataView(data.buffer)
  const word = at => view.getUint32(at, true)
  data.set(bytes)
  const length = meter[method](bytes.length)
  const copy = data.slice(2097152, 2097152 + length)
  const sites = Array.from({ length: word(4001200) }, (_, i) => {
    const at = 1048576 + i * 16
    return [word(at), word(at + 4)]
  })
  console.log(method, digest(copy), sites.map(([, at]) => at).join(","))
  if (mode === "--baseline" && !zero && !grow) {
    // The pinned driver splits the offset or lane bytes into extra sites.
    const extra = [[0, 68], [0, 69], [1, 79], [1, 80], [2, 98], [2, 99]]
    assert.deepEqual(sites, expected.concat(extra).sort((a, b) => a[1] - b[1]))
    assert.equal(WebAssembly.validate(copy), false)
    return
  }
  assert.deepEqual(sites, expected)
  const events = []
  const e = instance(copy, { watt: { tick: id => events.push(id) } })
  const pages = []
  invoke(e, grow, zero, () => {
    if (method === "instrument") pages.push(e["__watt_pages_" + sites[1][1]].value)
  })
  if (method === "trace") {
    const ids = sites.map((_, i) => i)
    assert.deepEqual(events, grow ? [...ids, ...ids] : ids)
    return
  }
  for (const [, at] of sites) assert.equal(e["__watt_hits_" + at].value, grow ? 2n : 1n)
  if (grow) {
    const at = sites[1][1]
    assert.equal(bytes[at], 0x40)
    const total = mode === "--baseline" && !zero ? 0n : 1n
    assert.deepEqual(pages, [total, total])
    console.log("grow at", at, "actual cumulative pages 1,1 counted", pages.join(","))
  }
}

const bindings = assemble("aliases")
aliases(bindings, true)
aliases(bindings, false)
let meter
if (path) {
  const bytes = readFileSync(path)
  console.log("measure.wasm", digest(bytes))
  meter = instance(bytes)
}
for (const grow of [false, true]) {
  for (const zero of [true, false]) {
    const bytes = assemble(grow ? "profile-grow" : "profile-access", zero)
    invoke(instance(bytes), grow, zero)
    if (!meter) continue
    const expected = offsets(bytes)
    assert.equal(expected.length, grow ? 2 : 10)
    for (const method of ["instrument", "trace"]) rewrite(meter, method, bytes, expected, grow, zero)
  }
}
console.log("PASS", mode, "import identity, growth, scalar and SIMD access controls")
