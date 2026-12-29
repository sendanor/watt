// Local paired measurements. Run with the matching built source.wasm as argv[2].
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { hrtime } from "node:process"
import { WASI } from "node:wasi"

const sourcePath = process.argv[2]
assert(sourcePath, "Usage: node scripts/measure-simd-hints.mjs SOURCE.wasm")
const sourceTool = new WebAssembly.Module(readFileSync(sourcePath))
const work = mkdtempSync(join(tmpdir(), "watt-simd-measure-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

const kernelParams = "(param $base i32) (param $a i32) (param $b i32) (param $c i32) (param $d i32)"
const result = "(result i32 i32 i32 i32)"
const lanes = ["a", "b", "c", "d"]
const scalar = lanes.map((name, i) =>
  `(local.set $out${i} (i32.add (local.get $${name}) (local.get $base)))`).join("\n    ")
const simd = `(local.set $vector
      (i32x4.add
        (i32x4.replace_lane 3
          (i32x4.replace_lane 2
            (i32x4.replace_lane 1 (i32x4.splat (local.get $a)) (local.get $b))
            (local.get $c))
          (local.get $d))
        (i32x4.splat (local.get $base))))
    ${lanes.map((_, i) => `(local.set $out${i} (i32x4.extract_lane ${i} (local.get $vector)))`).join("\n    ")}`
const fixture = impl => `(module
  (func $quad (export "quad") ${kernelParams} ${result}
    (local $out0 i32) (local $out1 i32) (local $out2 i32) (local $out3 i32)
    ${impl === simd ? "(local $vector v128)" : ""}
    ${impl}
    local.get $out0 local.get $out1 local.get $out2 local.get $out3)
  (func (export "work") (param $remaining i32) ${kernelParams} ${result}
    (local $first i32)
    (block $done
      (loop $repeat
        (br_if $done (i32.eqz (local.get $remaining)))
        (call $quad (local.get $base) (local.get $a) (local.get $b) (local.get $c) (local.get $d))
        local.set $c
        local.set $b
        local.set $a
        local.set $first
        (local.set $d (local.get $first))
        (local.set $base (i32.xor (local.get $remaining) (i32.xor (local.get $base) (local.get $c))))
        (local.set $remaining (i32.sub (local.get $remaining) (i32.const 1)))
        (br $repeat)))
    local.get $a local.get $b local.get $c local.get $d))
`

function build(name, wat) {
  const input = join(work, name + ".wat")
  const output = join(work, name + ".wasm")
  writeFileSync(input, wat)
  execFileSync(process.env.WAT2WASM || "wat2wasm", [input, "-o", output], { stdio: "inherit" })
  return new WebAssembly.Instance(new WebAssembly.Module(readFileSync(output))).exports
}

function hints(name) {
  const file = join(work, name + ".json")
  const stdout = openSync(file, "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["source", "lint", name + ".wat", "--simd-hints", "--strict", "--json"],
      preopens: { "/home": work }, stdout, returnOnExit: true,
    })
    assert.equal(wasi.start(new WebAssembly.Instance(sourceTool, wasi.getImportObject())), 0)
  } finally {
    closeSync(stdout)
  }
  const report = JSON.parse(readFileSync(file, "utf8"))
  assert.deepEqual(report.diagnostics, [])
  return report.hints
}

const signed32 = n => Number(BigInt.asIntN(32, n))
const reference = ([base, ...values]) => values.map(value => signed32(BigInt(base) + BigInt(value)))

function workReference(rounds, input) {
  let [base, ...values] = input
  for (let remaining = rounds; remaining > 0; remaining--) {
    const [sum0, sum1, sum2, sum3] = reference([base, ...values])
    values = [sum1, sum2, sum3, sum0]
    base = signed32(BigInt(remaining) ^ BigInt(base) ^ BigInt(sum3))
  }
  return values
}

function time(worker, rounds, input, expected) {
  const start = hrtime.bigint()
  const actual = worker.work(rounds, ...input)
  const elapsed = hrtime.bigint() - start
  assert.deepEqual(actual, expected)
  return Number(elapsed)
}

const corpus = [
  [0, 0, 1, -1, 0x7fff_ffff],
  [0x7fff_ffff, 1, 0, -1, -0x8000_0000],
  [-0x8000_0000, -1, 1, 0x7fff_ffff, -0x8000_0000],
  [-1, -0x8000_0000, 17, -19, 0],
  [0x4000_0000, 0x4000_0000, 0x7654_3210, -0x4000_0000, -0x7000_0000],
]

try {
  const workers = {
    scalar: build("scalar", fixture(scalar)),
    simd: build("simd", fixture(simd)),
  }
  const scalarHints = hints("scalar")
  assert.equal(scalarHints.length, 1)
  assert.equal(scalarHints[0].code, "SIMD_I32_QUAD")
  assert.deepEqual(hints("simd"), [])
  for (const input of corpus) {
    for (const worker of Object.values(workers)) {
      assert.deepEqual(worker.quad(...input), reference(input))
      for (const rounds of [0, 1, 19, 4096]) {
        assert.deepEqual(worker.work(rounds, ...input), workReference(rounds, input))
      }
    }
  }

  const rounds = 65536
  const warmupInput = corpus.at(-1)
  const warmupExpected = workReference(rounds, warmupInput)
  for (const worker of Object.values(workers)) {
    assert.deepEqual(worker.work(rounds, ...warmupInput), warmupExpected)
  }

  const samples = []
  const names = Object.keys(workers)
  for (let pair = 0; pair < 8; pair++) {
    const input = corpus[pair % corpus.length]
    const expected = workReference(rounds, input)
    const order = pair % 2 === 0 ? names : [...names].reverse()
    const sample = { order, input }
    for (const name of order) sample[name] = time(workers[name], rounds, input, expected)
    samples.push(sample)
  }
  const median = name => {
    const times = samples.map(sample => sample[name]).sort((a, b) => a - b)
    return (times[3] + times[4]) / 2
  }
  console.log(JSON.stringify({
    node: process.version, rounds, warmupRounds: rounds, unit: "ns per whole workload",
    packing: "performed for each SIMD kernel call",
    median: { scalar: median("scalar"), simd: median("simd") },
    samples,
  }, null, 2))
} finally {
  rmSync(work, { recursive: true, force: true })
}
