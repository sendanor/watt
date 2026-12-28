// Independent test reader for https://webassembly.github.io/spec/metadata/code/binary.html
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { unlinkSync, writeFileSync } from "node:fs"
import { join } from "node:path"

const name = Buffer.from("metadata.code.branch_hint")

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
  writeFileSync(file, bytes, { flag: "wx" })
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

// The caller supplies a Buffer and its private scratch directory. Removing
// just the hint section also makes an exact scalar comparison possible.
export function inspectHints(bytes, scratch) {
  new WebAssembly.Module(bytes)
  const module = reader(bytes)
  module.take(8)
  let code = false, hints, stripped = bytes
  while (!module.done()) {
    const start = module.position()
    const id = module.take(1)[0]
    const section = reader(module.take(module.u32()))
    if (id === 10) code = true
    if (id !== 0 || !section.take(section.u32()).equals(name)) continue
    assert.ok(!code && !hints, "expected one branch hint section before code")
    hints = section
    stripped = Buffer.concat([bytes.subarray(0, start), bytes.subarray(module.position())])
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
