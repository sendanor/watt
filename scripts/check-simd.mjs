// WATT=... node scripts/check-simd.mjs c1.wasm c3.wasm
// Use --profile-only in place of C1 for the short C0/C3 profile check.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

// Keep this list independent of the compiler's opcode and operand tables.
// The floating inputs are finite and positive in both lane interpretations.
const a = "v128.const f32x4 1.25 2.5 3.75 4"
const b = "v128.const f32x4 4 3.75 2.5 1.25"
const mask = "v128.const i16x8 -32768 65535 -1 0 1 2 3 4"
const scalar = { i32: "i32.const 5", i64: "i64.const -129", f32: "f32.const -1.5", f64: "f64.const 2.5" }
const probes = []
function add(op, args, result = "v128") {
  probes.push({ name: op.split(" ")[0], op, args, result })
}
function group(shape, names, args = [a, b], result) {
  for (const name of names.split(" ")) add(shape + "." + name, args, result)
}

// The address plus a multi-byte offset falls outside the result at [0,16).
const memarg = " offset=131 align=1"
for (const op of ["load", "load32_zero", "load64_zero", "load8x8_s", "load8x8_u",
  "load16x4_s", "load16x4_u", "load32x2_s", "load32x2_u"]) {
  add("v128." + op + memarg, [scalar.i32])
}
add("v128.store" + memarg, [scalar.i32, a], null)
for (const width of [8, 16, 32, 64]) {
  const last = 128 / width - 1
  add(`v128.load${width}_splat` + memarg, [scalar.i32])
  add(`v128.load${width}_lane${memarg} ${last}`, [scalar.i32, a])
  add(`v128.store${width}_lane${memarg} ${last}`, [scalar.i32, a], null)
}
add("v128.const i8x16 -128 255 0 1 2 3 4 5 6 7 8 9 10 11 12 13", [])
add("i8x16.shuffle 31 0 30 1 29 2 28 3 27 4 26 5 25 6 24 7", [a, b])
group("v128", "not", [a])
group("v128", "any_true", [a], "i32")
group("v128", "and or xor andnot")
group("v128", "bitselect", [a, b, mask])
group("i8x16", "swizzle narrow_i16x8_s narrow_i16x8_u")
group("i8x16", "popcnt", [mask])
group("i16x8", "narrow_i32x4_s narrow_i32x4_u q15mulr_sat_s")
group("i32x4", "dot_i16x8_s")

for (const width of [8, 16, 32, 64]) {
  const shape = `i${width}x${128 / width}`
  const input = width === 64 ? "i64" : "i32"
  const lane = 128 / width - 1
  add(shape + ".splat", [scalar[input]])
  for (const suffix of width < 32 ? ["_s", "_u"] : [""]) {
    add(`${shape}.extract_lane${suffix} ${lane}`, [mask], input)
  }
  add(`${shape}.replace_lane ${lane}`, [mask, scalar[input]])
  group(shape, "eq ne lt_s gt_s le_s ge_s add sub")
  group(shape, "abs neg", [mask])
  group(shape, "all_true bitmask", [mask], "i32")
  group(shape, "shl shr_s shr_u", [mask, scalar.i32])
  if (width < 64) group(shape, "lt_u gt_u le_u ge_u min_s min_u max_s max_u")
  if (width < 32) group(shape, "add_sat_s add_sat_u sub_sat_s sub_sat_u avgr_u")
  if (width === 8) continue
  group(shape, "mul")
  const narrow = `i${width / 2}x${256 / width}`
  for (const sign of ["s", "u"]) {
    if (width < 64) add(`${shape}.extadd_pairwise_${narrow}_${sign}`, [mask])
    for (const half of ["low", "high"]) {
      add(`${shape}.extend_${half}_${narrow}_${sign}`, [mask])
      add(`${shape}.extmul_${half}_${narrow}_${sign}`, [mask, a])
    }
  }
}
for (const [shape, input, lane] of [["f32x4", "f32", 3], ["f64x2", "f64", 1]]) {
  add(shape + ".splat", [scalar[input]])
  add(`${shape}.extract_lane ${lane}`, [a], input)
  add(`${shape}.replace_lane ${lane}`, [a, scalar[input]])
  group(shape, "eq ne lt gt le ge add sub mul div min max pmin pmax")
  group(shape, "abs neg sqrt ceil floor trunc nearest", [a])
}
group("f32x4", "demote_f64x2_zero convert_i32x4_s convert_i32x4_u", [a])
group("f64x2", "promote_low_f32x4 convert_low_i32x4_s convert_low_i32x4_u", [a])
group("i32x4", "trunc_sat_f32x4_s trunc_sat_f32x4_u trunc_sat_f64x2_s_zero trunc_sat_f64x2_u_zero", [a])
assert.equal(probes.length, 236)
assert.equal(new Set(probes.map(p => p.name)).size, 236)

function matrix(folded) {
  const apply = (op, args) => folded ? "(" + [op, ...args].join(" ") + ")" : [...args, op].join(" ")
  const functions = probes.map(({ name, op, args, result }) => {
    let code = apply(op, args.map(arg => apply(arg, [])))
    if (result) code = apply(result + ".store", [apply("i32.const 0", []), code])
    return `  (func (export "${name}") ${code})`
  })
  return ['(module (memory (export "memory") 1)', ...functions, ")"].join("\n")
}

// Compare just the instruction bodies. Encoders can use different type
// indices, custom sections and padded lengths. V8 validates the module first.
function bodies(bytes) {
  let at = 8
  function size() {
    let n = 0
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++]
      n |= (byte & 127) << shift
      if (byte < 128) return n
    }
  }
  while (at < bytes.length) {
    const section = bytes[at++]
    const length = size()
    if (section === 10) return Array.from({ length: size() }, () => {
      const n = size()
      at += n
      return bytes.subarray(at - n, at)
    })
    at += length
  }
  assert.fail("Missing code section")
}

function observe(bytes) {
  const exports = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
  const memory = new Uint8Array(exports.memory.buffer, 0, 160)
  const code = bodies(bytes)
  assert.equal(code.length, probes.length)
  return probes.map(({ name }, i) => {
    for (let j = 0; j < memory.length; j++) memory[j] = j
    exports[name]()
    return { body: code[i], memory: memory.slice() }
  })
}

const types = `(module
  (type $roundtrip (func (param v128) (result v128)))
  (table 1 funcref)
  (elem (i32.const 0) func $copy)
  (memory (export "memory") 1)
  (global $seed (mut v128) (v128.const i32x4 -2147483648 4294967295 3 4))
  (func $copy (type $roundtrip) (local $v v128)
    local.get 0 local.set $v local.get $v block (type $roundtrip) end)
  (func (export "probe") (param $n i32) (result i32)
    (global.set $seed (i32x4.replace_lane 2 (global.get $seed) (local.get $n)))
    (block (result v128) (call_indirect (type $roundtrip) (global.get $seed) (i32.const 0)))
    i32x4.extract_lane 2)
  (func (export "edge") (param i32) (result i32)
    (i8x16.extract_lane_u 15 (v128.load (local.get 0))))
  (func (export "bits")
    (v128.store (i32.const 0) (v128.const i64x2 -9223372036854775808 18446744073709551615))
    (v128.store (i32.const 16) (v128.const f64x2 -0 nan:0x8000000000042))
    (v128.store (i32.const 32) (global.get $seed))
    (v128.store32_lane 2 (i32.const 48) (global.get $seed))))`
// Exercise the same vector code with a scalar alias and an explicit memory index.
const typed = types.replace("(module", "(module (alias $Count i32)")
  .replace("(param $n i32)", "(param $n $Count)")
  .replace("v128.store32_lane 2", "v128.store32_lane 0 2")

// Vector values can cross a source link or a native Wasm import. Only
// the external entry point needs a scalar result for the CLI and JS.
const addOne = `(func (export "inc") (param v128) (result v128)
  (i32x4.add (local.get 0) (i32x4.splat (i32.const 1))))`
const provider = `(module
  (global (export "seed") v128 (v128.const i32x4 0 41 2 3))
  ${addOne})`
const consumer = `(module
  (import "vectors" "seed" (global $seed v128))
  (import "vectors" "inc" (func $inc (param v128) (result v128)))
  (global $copy v128 (global.get $seed))
  (func (export "main") (result i32)
    (i32x4.extract_lane 1 (call $inc (global.get $copy)))))`
const linked = `(module
  (import-source "inc.watt" "inc" (func $inc (param v128) (result v128)))
  (func (export "main") (result i32)
    (i32x4.extract_lane 1 (call $inc (v128.const i32x4 0 41 2 3)))))`
const instance = (bytes, imports) => new WebAssembly.Instance(new WebAssembly.Module(bytes), imports).exports

function checkTypes(bytes) {
  const { probe, edge, bits, memory } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
  assert.equal(probe(42), 42)
  assert.equal(probe(-7), -7)
  const view = new DataView(memory.buffer)
  view.setUint8(65535, 241)
  assert.equal(edge(65520), 241)
  assert.throws(() => edge(65521), WebAssembly.RuntimeError)
  bits()
  assert.deepEqual([0, 8, 16, 24].map(offset => view.getBigUint64(offset, true)),
    [1n << 63n, (1n << 64n) - 1n, 1n << 63n, 0x7ff8000000000042n])
  assert.deepEqual([32, 36, 40, 44, 48].map(offset => view.getInt32(offset, true)),
    [-2147483648, -1, -7, 4, -7])
}

const invalid = [
  "i32.const 1 v128.not drop",
  `(drop (i32x4.add (${a}) (i32.const 0)))`,
  `${a} i8x16.extract_lane_u 16 drop`,
  `${a} i8x16.extract_lane_s -1 drop`,
  `${a} i64.const 0 i64x2.replace_lane 2 drop`,
  `${a} ${b} i8x16.shuffle 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 32 drop`,
  "i32.const 0 v128.load align=32 drop",
  "i32.const 0 v128.load32_zero align=8 drop",
  "i32.const 0 v128.load align=3 drop",
  "i32.const 0 v128.load offset=4294967296 drop",
  "i32.const 0 v128.load offset=1 offset=2 drop",
  `(drop (v128.load8_lane align=2 0 (i32.const 0) (${a})))`,
  `i32.const 0 ${a} v128.store16_lane 8`,
  "v128.const i8x16 -129 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 drop",
  "v128.const i16x8 65536 1 2 3 4 5 6 7 drop",
  "v128.const i32x4 1 2 3 drop",
  "v128.const i4x32 0 drop",
  `${a} i32.const 0 i8x16.relaxed_swizzle drop`,
  `${a} ${b} f32x4.relaxed_madd drop`,
  `${a} v128.unknown drop`,
].map(code => `(module (memory 1) (func ${code}))`)

const cli = resolve(process.env.WATT || "target/debug/watt")
const relaxedOnly = process.argv[4] === "--relaxed-only"
assert.equal(process.argv.length, relaxedOnly ? 5 : 4, "Supply C1 and C3 [--relaxed-only] or --profile-only and C3")
const profileOnly = process.argv[2] === "--profile-only"
assert.ok(!(profileOnly && relaxedOnly))
const compilers = new Map([["C0", null]])
if (!profileOnly) compilers.set("C1", new WebAssembly.Module(readFileSync(process.argv[2])))
compilers.set("C3", new WebAssembly.Module(readFileSync(process.argv[3])))
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR
const dir = mkdtempSync(join(tmpdir(), "watt-simd-"))
const output = join(dir, "out.wasm")

function reference(file, text, status = 0, flags = []) {
  writeFileSync(join(dir, file), text)
  if (!status) rmSync(join(dir, "ref.wasm"), { force: true })
  const run = spawnSync("wat2wasm", [...flags, file, "-o", "ref.wasm"], { cwd: dir, timeout: 30000 })
  if (run.error) throw run.error
  assert.equal(run.status, status, file + " " + text.slice(0, 128) + "\n" + run.stderr)
  if (status) return assert.ok(run.stderr.length)
  return readFileSync(join(dir, "ref.wasm"))
}

function build(stage, file, status = 0, expectedError) {
  const args = ["build", file, "-o", "out.wasm"]
  // Check each stage independently. Rejection cases keep the previous bytes.
  if (!status) rmSync(output, { force: true })
  const compiler = compilers.get(stage)
  let actual, diagnostic
  if (compiler) {
    const log = join(dir, "errors")
    const stderr = openSync(log, "w")
    try {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", ...args], preopens: { "/home": dir }, returnOnExit: true, stderr,
      })
      actual = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    } finally {
      closeSync(stderr)
    }
    diagnostic = readFileSync(log, "utf8")
  } else {
    const run = spawnSync(cli, args, { cwd: dir, env, timeout: 60000 })
    if (run.error) throw run.error
    actual = run.status
    diagnostic = run.stderr.toString()
  }
  const label = stage + " " + (status ? readFileSync(join(dir, file), "utf8") : file)
  assert.equal(actual, status, label + "\n" + diagnostic)
  if (status) assert.ok(diagnostic.trim(), label)
  if (expectedError) assert.match(diagnostic, expectedError, label)
  return readFileSync(output)
}

// A disabled validator must reject the same vector bytes the default one
// accepts. The scalar module catches a misspelled or unsupported flag.
function checkProfile() {
  const lane = n => `(module (func (export "main") (result i32)
    (i32x4.extract_lane ${n} (v128.const i32x4 1 2 3 42))))`
  const scalar = '(module (func (export "main") (result i32) i32.const 42))'
  function run(tool, args, status = 0) {
    const result = spawnSync(tool, args, { cwd: dir, env, timeout: 30000 })
    if (result.error) throw result.error
    assert.equal(result.status, status, [tool, ...args].join(" ") + "\n" + result.stderr)
    if (status) assert.ok(result.stderr.length)
    return result.stdout.toString()
  }
  for (const [file, text] of [["scalar.wat", scalar], ["lane.wat", lane(3)]]) {
    const ref = reference(file, text)
    for (const stage of ["WABT", ...compilers.keys()]) {
      const bytes = stage === "WABT" ? ref : build(stage, file)
      const binary = stage === "WABT" ? "ref.wasm" : "out.wasm"
      run("wasm-validate", [binary])
      run("wasm-validate", ["--disable-simd", binary], text === scalar ? 0 : 1)
      assert.equal(instance(bytes).main(), 42, stage + " " + file)
      assert.equal(run(cli, ["run", binary]), "42\n", stage + " " + file)
      if (text !== scalar && stage !== "WABT") {
        writeFileSync(join(dir, "bad.wat"), lane(4))
        assert.deepEqual(build(stage, "bad.wat", 2), bytes, stage)
      }
    }
  }
  reference("bad.wat", lane(4), 1)
  console.log("PASS SIMD validation with and without vectors, lane bounds and scalar execution")
}

function checkMatrix() {
  for (const [file, text] of [["flat.wat", matrix(false)], ["folded.wat", matrix(true)]]) {
    const expected = observe(reference(file, text))
    for (const stage of compilers.keys()) {
      const actual = observe(build(stage, file))
      probes.forEach(({ name }, i) => assert.deepEqual(actual[i], expected[i], `${stage} ${file} ${name}`))
    }
  }
  checkTypes(reference("types.wat", types))
  for (const text of invalid) reference("bad.wat", text, 1)
  writeFileSync(join(dir, "typed.watt"), typed)
  for (const stage of compilers.keys()) {
    checkTypes(build(stage, "types.wat"))
    const good = build(stage, "typed.watt")
    checkTypes(good)
    for (const text of invalid) {
      writeFileSync(join(dir, "bad.wat"), text)
      assert.deepEqual(build(stage, "bad.wat", 2), good, text)
    }
  }
  const vectors = instance(reference("provider.wat", provider))
  assert.equal(instance(reference("consumer.wat", consumer), { vectors }).main(), 42)
  writeFileSync(join(dir, "linked.watt"), linked)
  const inc = `(module ${addOne})`
  for (const stage of compilers.keys()) {
    const vectors = instance(build(stage, "provider.wat"))
    assert.equal(instance(build(stage, "consumer.wat"), { vectors }).main(), 42)
    writeFileSync(join(dir, "inc.watt"), inc)
    const good = build(stage, "linked.watt")
    assert.equal(instance(good).main(), 42)
    // Both modules remain well typed in isolation. Only the link fails.
    writeFileSync(join(dir, "inc.watt"), inc.replace("(param v128)", "(param i32)")
      .replace("(local.get 0)", "(i32x4.splat (local.get 0))"))
    assert.deepEqual(build(stage, "linked.watt", 2), good)
  }
  console.log(`PASS ${probes.length} stable SIMD operations, flat and folded, vector types, imports, source links and ${invalid.length} rejections`)
}

// Compare emitted code without instantiating any relaxed target. WABT
// supplies the opcode oracle independently of WATT's descriptor table.
function checkRelaxed() {
  const fixture = name => readFileSync(new URL("../tests/relaxed-simd/" + name + ".txt", import.meta.url), "utf8")
  const flags = ["--enable-relaxed-simd"]
  function validate(bytes) {
    const run = spawnSync("wasm-validate", [...flags, "-"], { input: bytes, timeout: 10000 })
    if (run.error) throw run.error
    assert.equal(run.status, 0, run.stderr.toString())
    assert.ok(WebAssembly.validate(bytes))
  }
  const flat = fixture("operators.wat")
  const folded = flat.replace(/((?:local\.get \d )+)(\w+\.relaxed_\w+)/g,
    (_, reads, op) => "(" + op + reads.replace(/(local\.get \d) /g, " ($1)") + ")")
  assert.equal(folded.match(/\(\w+\.relaxed_/g).length, 20)
  const core = fixture("core.wat")
  const invalid = fixture("invalid").trim().split("\n")
  for (const text of invalid) reference("bad.wat", text, 1, flags)
  for (const [file, text] of [["flat.wat", flat], ["folded.wat", folded], ["vectors.wat", core]]) {
    const expected = bodies(reference(file, text, 0, flags))
    for (const stage of compilers.keys()) {
      const bytes = build(stage, file)
      validate(bytes)
      assert.deepEqual(bodies(bytes), expected, stage + " " + file)
    }
  }
  writeFileSync(join(dir, "linked.watt"), fixture("linked.watt"))
  for (const stage of compilers.keys()) {
    writeFileSync(join(dir, "vectors.wat"), core)
    const good = build(stage, "linked.watt")
    validate(good)
    assert.ok(bodies(good).some(body => body.includes(Buffer.from([0xfd, 0x80, 2]))))
    writeFileSync(join(dir, "vectors.wat"), core.replace("(local.get 1)", "(i32.const 0)"))
    assert.deepEqual(build(stage, "linked.watt", 2), good)
    for (const [index, text] of invalid.entries()) {
      writeFileSync(join(dir, "bad.wat"), text)
      // The pinned invalid control and its relaxed counterpart must get
      // past parsing. Unknown opcodes are a failure for these two cases.
      const typeError = index < 2 ? /type mismatch|TYPE_MISMATCH/ : undefined
      assert.deepEqual(build(stage, "bad.wat", 2, typeError), good)
    }
  }
  console.log("PASS 20 relaxed SIMD operations in flat and folded WAT, typed linking and operand rejection")
}

try {
  if (!relaxedOnly) checkProfile()
  if (!profileOnly && !relaxedOnly) checkMatrix()
  if (!profileOnly) checkRelaxed()
} finally {
  rmSync(dir, { recursive: true, force: true })
}
