// WATT-068 reference only. WABT and V8 exchange bytes in memory.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { readFileSync } from "node:fs"

function wabt(tool, args, input, status = 0) {
  const result = spawnSync(tool, args, { input, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, tool + "\n" + result.stderr)
  if (status) assert.ok(result.stderr.length)
  return result.stdout
}

const enable = "--enable-relaxed-simd"
const assemble = (source, flags = [], status) =>
  wabt("wat2wasm", [...flags, "-", "-o", "-"], source, status)
const validate = (bytes, flags = [], status) =>
  wabt("wasm-validate", [...flags, "-"], bytes, status)

function runner(bytes) {
  const { memory, probe } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
  const buffer = Buffer.from(memory.buffer)
  return input => {
    assert.equal(input.length, 16)
    buffer.set(input)
    buffer.fill(0xaa, 16, 32)
    probe()
    assert.deepEqual(buffer.subarray(0, 16), input)
    return buffer.subarray(16, 32)
  }
}

function pair(file, relaxed, stable) {
  const source = readFileSync(new URL(file, import.meta.url), "utf8")
  const control = assemble(source.replace(relaxed, stable))
  validate(control)

  // Each module has exactly one relaxed instruction. Check the gate on
  // both sides of encoding before using the same bytes in V8.
  assemble(source, [], 1)
  const candidate = assemble(source, [enable])
  validate(candidate, [], 1)
  validate(candidate, [enable])

  // Change only the second operand. A syntax error would also fail the
  // unchecked assembly, so it cannot stand in for the expected type error.
  const wrong = source.replace("v128.load", "i32.load")
  assemble(wrong, [enable], 1)
  const invalid = assemble(wrong, [enable, "--no-check"])
  validate(invalid, [enable], 1)
  assert.throws(() => new WebAssembly.Module(invalid), WebAssembly.CompileError)
  return { stable: runner(control), relaxed: runner(candidate) }
}

// One potentially ambiguous lane per vector. Its permitted outcomes
// never relax the equality check on any of the other lanes.
function check(pair, input, stable, alternative) {
  const allows = bytes => bytes.equals(stable) || bytes.equals(alternative)
  assert.deepEqual(pair.stable(input), stable)
  const actual = pair.relaxed(input)
  assert.ok(allows(actual), "Unexpected lanes " + actual.toString("hex") + " for " + input.toString("hex"))
  return allows
}

const swizzle = pair("swizzle.wat.txt", "i8x16.relaxed_swizzle", "i8x16.swizzle")
for (let index = 0; index <= 255; index++) {
  const input = Buffer.from([index, 0, 15, 128, 255, 1, 7, 10, 9, 8, 2, 3, 4, 5, 6, 11])
  const stable = input.map(i => i < 16 ? i + 1 : 0)
  const masked = input.map(i => i < 128 ? (i & 15) + 1 : 0)
  const allows = check(swizzle, input, stable, masked)
  // Exercise both choices even on a machine that always selects the first.
  if (index === 31) {
    const row = first => Buffer.from([first, 1, 16, 0, 0, 2, 8, 11, 10, 9, 3, 4, 5, 6, 7, 12])
    assert.ok(allows(row(0)) && allows(row(16)) && !allows(row(15)))
  }
}

function signed(lanes) {
  const buffer = Buffer.alloc(16)
  lanes.forEach((value, i) => buffer.writeInt16LE(value, 2 * i))
  return buffer
}

const q15 = pair("q15.wat.txt", "i16x8.relaxed_q15mulr_s", "i16x8.q15mulr_sat_s")
const left = [-32768, 32767, 16384, -16384, -32768, 1, -1, 0]
const right = [-32768, 32767, 16384, 16384, 16384, 16384, 16384, -32768]
const products = left.map((x, i) => Math.floor((x * right[i] + 16384) / 32768))
const saturated = signed(products.map(v => Math.min(v, 32767)))
const wrapped = signed(products.map(v => (v << 16) >> 16))
const allows = check(q15, signed(right), saturated, wrapped)
// Only lane zero overflows. Lanes 5 and 6 round +0.5 and -0.5 toward +∞.
const row = first => signed([first, 32766, 8192, -8192, -16384, 1, 0, 0])
assert.ok(allows(row(32767)) && allows(row(-32768)) && !allows(row(-32767)))
console.log("PASS WABT/V8 relaxed SIMD: 256 swizzle indices, Q15, stable controls and two operand rejections")
