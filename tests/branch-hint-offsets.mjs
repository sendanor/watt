// Independent test reader for https://webassembly.github.io/spec/metadata/code/binary.html
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { unlinkSync, writeFileSync } from "node:fs"
import { join } from "node:path"

// Accept padded section sizes emitted by the guest. Keep every read within
// its section, including the last byte of a five-byte unsigned LEB128.
function reader(bytes) {
  let at = 0
  function take(n) {
    assert.ok(n <= bytes.length - at, "truncated field")
    at += n
    return bytes.subarray(at - n, at)
  }
  function u32() {
    let n = 0
    for (let shift = 0; ; shift += 7) {
      const byte = take(1)[0]
      assert.ok(shift < 28 || byte < 16, "u32 overflow")
      n += (byte & 127) * 2 ** shift
      if (byte < 128) return n
    }
  }
  return { take, u32, position: () => at, done: () => at === bytes.length }
}

// WABT decodes instruction boundaries independently of both WATT compilers.
// Its func[N] address is the locals vector start, after the body size.
function branches(bytes, scratch) {
  const file = join(scratch, "decoded.wasm")
  // wasm-objdump treats even unknown metadata.code.* payloads as records.
  // Body-relative offsets are unchanged in a code-only inspection copy.
  const core = [...sections(bytes)].filter(s => s.id).map(s => s.raw)
  writeFileSync(file, Buffer.concat([bytes.subarray(0, 8), ...core]), { flag: "wx" })
  let asm
  try {
    asm = execFileSync("wasm-objdump", ["-d", file], { encoding: "utf8", timeout: 10000 })
  } finally {
    unlinkSync(file)
  }
  const functions = new Map()
  let start, sites
  for (const line of asm.split("\n")) {
    const body = /^([0-9a-f]+) func\[(\d+)\]/.exec(line)
    if (body) {
      start = parseInt(body[1], 16)
      sites = new Map()
      functions.set(Number(body[2]), sites)
    }
    const op = /^\s+([0-9a-f]+):[^|]*\|\s+(if|br_if)\b/.exec(line)
    if (op) sites.set(parseInt(op[1], 16) - start, op[2])
  }
  return functions
}

// Keep repeated custom sections separate. The original framing is needed
// for byte comparisons because the guest uses padded section lengths.
export function* sections(bytes) {
  new WebAssembly.Module(bytes)
  const module = reader(bytes)
  module.take(8)
  while (!module.done()) {
    const start = module.position()
    const id = module.take(1)[0]
    const data = module.take(module.u32())
    const raw = bytes.subarray(start, module.position())
    if (id) {
      yield { id, raw }
    } else {
      const section = reader(data)
      const name = section.take(section.u32()).toString("utf8")
      yield { id, name, payload: data.subarray(section.position()), raw }
    }
  }
}

// The caller supplies a Buffer and its private scratch directory. Removing
// just the hint section also makes an exact scalar comparison possible.
export function inspectHints(bytes, scratch) {
  let code = false, hints, stripped = bytes
  for (const { id, name, payload, raw } of sections(bytes)) {
    if (id === 10) code = true
    if (name !== "metadata.code.branch_hint") continue
    assert.ok(!code && !hints, "expected one branch hint section before code")
    hints = reader(payload)
    const start = raw.byteOffset - bytes.byteOffset
    stripped = Buffer.concat([bytes.subarray(0, start), bytes.subarray(start + raw.length)])
  }

  const rows = []
  if (hints) {
    const functions = branches(stripped, scratch)
    let last = -1
    for (let count = hints.u32(); count > 0; count--) {
      const index = hints.u32()
      assert.ok(index > last && functions.has(index), "invalid or unordered function")
      last = index
      let previous = -1
      for (let n = hints.u32(); n > 0; n--) {
        const offset = hints.u32()
        assert.ok(offset > previous, "duplicate or unordered offset")
        previous = offset
        const opcode = functions.get(index).get(offset)
        assert.ok(opcode, "expected if or br_if at an instruction boundary")
        assert.equal(hints.u32(), 1, "expected one payload byte")
        const value = hints.take(1)[0]
        assert.ok(value <= 1, "invalid hint value")
        rows.push([index, offset, opcode, value])
      }
    }
    assert.ok(hints.done(), "trailing hint data")
  }
  return { rows, stripped }
}
