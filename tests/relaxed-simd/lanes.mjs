// WATT-162. Isolated Node/V8 reference for the 20 Core relaxed SIMD operations.
// WABT and optional WATT compilers produce the probe. Scalar JS defines its answers.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { endianness, tmpdir } from "node:os"
import { join } from "node:path"

assert.equal(endianness(), "LE", "This probe views Wasm memory with typed arrays")
const cases = []
const arities = new Map()
const bytes = lanes => Buffer.from(lanes.buffer, lanes.byteOffset, lanes.byteLength)
function add(name, inputs, ...outputs) {
  for (const vector of [...inputs, ...outputs]) assert.equal(vector.byteLength, 16, name)
  if (arities.has(name)) assert.equal(arities.get(name), inputs.length)
  arities.set(name, inputs.length)
  cases.push({ name, inputs: inputs.map(bytes), allowed: outputs.map(bytes) })
}

const data = Uint8Array.from({ length: 16 }, (_, i) => 16 - i)
const indices = Uint8Array.of(0, 15, 16, 128, 255, 1, 2, 4, 8, 3, 5, 6, 9, 10, 11, 12)
add("i8x16.relaxed_swizzle", [data, indices],
  indices.map(i => i < 16 ? data[i] : 0), indices.map(i => i < 128 ? data[i & 15] : 0))

for (const [shape, F, n] of [["f32x4", Float32Array, 4], ["f64x2", Float64Array, 2]]) {
  const vec = (...lanes) => F.from(lanes.slice(0, n))
  // Keep the truncation inputs in range. The upper half of the f64 forms must be zero.
  for (const sign of ["s", "u"]) {
    const x = vec(sign === "s" ? -33.875 : 2 ** 31 + 512, 7.75, 0.125, 1024.5)
    const result = new Uint32Array(4)
    result.set(Array.from(x, Math.trunc))
    add(`i32x4.relaxed_trunc_${shape}_${sign}${n === 2 ? "_zero" : ""}`, [x], result)
  }

  // (1+d)(1-d) rounds to 1 in the input format. Exact cancellation leaves
  // -d² in the fused form and +0 when the product is rounded separately.
  const d = 2 ** (n === 4 ? -13 : -28)
  const a = vec(1 + d, 2, -4, 0.5)
  const b = vec(1 - d, -3, 8, 16)
  for (const sign of [1, -1]) {
    const c = vec(-sign, 1, -7, 3)
    const rounded = a.map((x, i) => i === 0 ? 0 : sign * x * b[i] + c[i])
    const fused = rounded.slice()
    fused[0] = -sign * d * d
    add(`${shape}.relaxed_${sign === 1 ? "madd" : "nmadd"}`, [a, b, c], rounded, fused)
  }

  for (const op of ["min", "max"]) {
    const name = `${shape}.relaxed_${op}`
    const left = vec(3, -9, 0.125, -5)
    const right = vec(-5, 42, -7, 3.5)
    add(name, [left, right], left.map((x, i) => Math[op](x, right[i])))
    // Compare bytes, including zero signs. One canonical NaN input allows
    // either sign of the canonical result or the other (numeric) operand.
    for (const zero of [-0, 0]) {
      const row = first => vec(first, zero, 1, 2)
      add(name, [row(-zero), row(zero)], row(-0), row(0))
    }
    const row = first => vec(first, 9, 1, 2)
    for (const pair of [[row(NaN), row(4)], [row(4), row(NaN)]]) {
      add(name, pair, row(NaN), row(-NaN), row(4))
    }
  }
}

for (const width of [8, 16, 32, 64]) {
  const x = data.map(i => 0x80 + i)
  const y = data.map(i => 63 - i)
  // Same mask byte throughout each lane. Test both bit selection and
  // selection by the high bit of the whole lane, including full masks.
  for (const masks of [[0, 255], [0x55, 0xaa]]) {
    const mask = data.map((_, i) => masks[Math.floor(i * 8 / width) % 2])
    const bits = mask.map((m, i) => (m & x[i]) | (~m & y[i]))
    const high = mask.map((m, i) => m & 128 ? x[i] : y[i])
    add(`i${width}x${128 / width}.relaxed_laneselect`, [x, y, mask], bits, high)
  }
}

const x = Int16Array.of(-32768, 32767, 1, -1, 5, -12, 400, -4096)
const y = Int16Array.of(-32768, 32767, 16384, 16384, -31500, 555, 812, -8192)
const q = Array.from(x, (v, i) => Math.floor((v * y[i] + 16384) / 32768))
add("i16x8.relaxed_q15mulr_s", [x, y], Int16Array.from(q, v => Math.min(v, 32767)), Int16Array.from(q))

// The i7 input stays nonnegative so signed and saturating dot products agree.
const lhs = Int8Array.of(-128, 127, 2, -4, 9, 0, 67, -2, 84, 52, -30, 71, -99, 2, 31, 69)
const rhs = Int8Array.of(127, 1, 23, 3, 88, 125, 7, 47, 21, 54, 65, 33, 99, 44, 13, 51)
const products = Array.from(lhs, (v, i) => v * rhs[i])
const dots = Int16Array.from({ length: 8 }, (_, i) => products[2 * i] + products[2 * i + 1])
const acc = Int32Array.of(-2147483648, -9, 2147483647, 512)
add("i16x8.relaxed_dot_i8x16_i7x16_s", [lhs, rhs], dots)
add("i32x4.relaxed_dot_i8x16_i7x16_add_s", [lhs, rhs, acc],
  acc.map((v, i) => v + dots[2 * i] + dots[2 * i + 1]))

assert.equal(arities.size, 20)
// Assign one explicit type per function so signature deduplication cannot
// obscure byte comparisons across compilers.
const source = `(module ${"(type (func)) ".repeat(arities.size)}(memory (export "memory") 1)
${Array.from(arities, ([name, arity], i) => {
  const load = Array.from({ length: arity }, (_, i) => `i32.const ${16 * i} v128.load`)
  return `  (func (export "${name}") (type ${i}) i32.const 48 ${load.join(" ")} ${name} v128.store)`
}).join("\n")}
)
`
const args = process.argv.slice(2)
if (args.length === 1 && args[0] === "--wat") {
  process.stdout.write(source)
} else {
  const reference = await compile()
  const encodings = [reference]
  if (args.length) encodings.push(await compile(null, ["--no-canonicalize-leb128s"]))
  check("WABT", reference, encodings)
  for (let i = 0; i < args.length; i += 2) {
    const [option, path] = args.slice(i, i + 2)
    assert.ok(path && ["--guest", "--artifact"].includes(option), "Expected --guest IMAGE or --artifact FILE")
    const input = readFileSync(path)
    check(path, option === "--guest" ? await compile(input) : input, encodings)
  }
}

async function compile(image, flags = []) {
  const dir = mkdtempSync(join(tmpdir(), "watt-lanes-"))
  try {
    writeFileSync(join(dir, "lanes.wat"), source)
    if (image) {
      const { WASI } = await import("node:wasi")
      const wasi = new WASI({
        version: "preview1", returnOnExit: true,
        args: ["compiler", "build", "lanes.wat", "-o", "lanes.wasm"], preopens: { "/home": dir },
      })
      assert.equal(wasi.start(new WebAssembly.Instance(new WebAssembly.Module(image), wasi.getImportObject())), 0)
    } else {
      execFileSync("wat2wasm", ["--enable-relaxed-simd", ...flags, "lanes.wat", "-o", "lanes.wasm"],
        { cwd: dir, timeout: 10000, stdio: "inherit" })
    }
    return readFileSync(join(dir, "lanes.wasm"))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

function check(label, actual, encodings) {
  // Reject arbitrary replacement binaries before instantiation.
  assert.ok(encodings.some(binary => binary.equals(actual)), label + " differs from the WABT probe")
  assert.ok(WebAssembly.validate(actual))
  const api = new WebAssembly.Instance(new WebAssembly.Module(actual)).exports
  const memory = Buffer.from(api.memory.buffer)
  for (const { name, inputs, allowed } of cases) {
    const input = Buffer.concat(inputs, 48)
    memory.set(input)
    memory.fill(0xcc, 48, 64)
    api[name]()
    assert.deepEqual(memory.subarray(0, 48), input, name)
    const result = memory.subarray(48, 64)
    assert.ok(allowed.some(row => row.equals(result)), name + " rejected lanes " + result.toString("hex"))
  }
  console.log("PASS", label, arities.size, "operators", cases.length, "vectors", createHash("sha256").update(actual).digest("hex"))
}
