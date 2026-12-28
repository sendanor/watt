// WATT=... node scripts/check-extended-const.mjs c1.wasm c3.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || "target/debug/watt")
const fixture = file => readFileSync(new URL("../tests/" + file, import.meta.url), "utf8")
const closed = fixture("extended-const-closed.wat.txt")
const imported = fixture("extended-const.wat.txt")
const invalid = fixture("extended-const-invalid.txt").trimEnd().split("\n")
const scalar = '(module (global (export "value") i32 (i32.const 42)) (global (export "zero") f64 f64.const -0))'
// Scalar globals before extended constants. The guest reserves five bytes
// for each section size, so equivalent C0 and guest modules differ on disk.
const scalarNative = "0061736d010000000612027f00412a0b7c004400000000000000800b0710020576616c75650300047a65726f0301"
const scalarGuest = "0061736d01000000069280808000027f00412a0b7c004400000000000000800b079080808000020576616c75650300047a65726f0301"
const guests = process.argv.slice(2).map(file => new WebAssembly.Module(readFileSync(file)))
assert.equal(guests.length, 2, "Supply the C1 and C3 compilers")
const work = mkdtempSync(join(tmpdir(), "watt-extended-const-"))
const input = join(work, "module.wat")
const output = join(work, "module.wasm")
const build = ["build", "module.wat", "-o", "module.wasm"]
const enable = ["--disable-reference-types", "--enable-extended-const"]
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

function run(command, args, expected = 0) {
  const result = spawnSync(command, args, { cwd: work, env: defaultHostEnv, timeout: 30000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, command + " " + args.join(" ") + "\n" + result.stderr)
  if (expected) assert.ok(result.stderr.length)
  return result.stdout.toString()
}

function compile(guest, source, status = 0) {
  writeFileSync(input, source)
  // Success must provide fresh bytes. Rejections must preserve the previous module.
  if (!status) rmSync(output, { force: true })
  if (guest) {
    const log = join(work, "diagnostic")
    const stderr = openSync(log, "w")
    try {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", ...build], preopens: { "/home": work },
        returnOnExit: true, stderr,
      })
      const actual = wasi.start(new WebAssembly.Instance(guest, wasi.getImportObject()))
      const diagnostic = readFileSync(log, "utf8")
      assert.equal(actual, status, source + "\n" + diagnostic)
      if (status) assert.match(diagnostic, /near byte [0-9]+/)
    } finally {
      closeSync(stderr)
    }
  } else {
    run(cli, build, status)
  }
  return readFileSync(output)
}

function check(source) {
  run("wasm-validate", [...enable, "module.wasm"])
  const module = new WebAssembly.Module(readFileSync(output))
  if (source === scalar) {
    run("wasm-validate", ["--disable-reference-types", "module.wasm"])
    const { value, zero } = new WebAssembly.Instance(module).exports
    assert.equal(value.value, 42)
    assert.equal(zero.value, -0)
    return
  }
  // The host must receive the instructions, including wrapping arithmetic.
  run("wasm-validate", ["--disable-reference-types", "module.wasm"], 1)
  if (source === closed) {
    assert.equal(new WebAssembly.Instance(module).exports.main(), 42)
    assert.equal(run(cli, ["run", "module.wasm"]), "42\n")
    return
  }
  assert.deepEqual(WebAssembly.Module.imports(module), ["base", "factor", "slot"]
    .map(name => ({ module: "state", name, kind: "global" })))
  const instantiate = (base, factor, slot) =>
    new WebAssembly.Instance(module, { state: { base, factor, slot } }).exports
  // First and last bytes of memory, last and first slots of the table.
  for (const [base, factor, slot] of [[-3, 0x7fffffffffffffffn, 2], [65532, -23n, 1]]) {
    const api = instantiate(base, factor, slot)
    assert.equal(api.low.value, (base + 4) * 3 - 1)
    assert.equal(api.wide.value, BigInt.asIntN(64, factor * 2n + 44n))
    assert.equal(api.copy.value, factor)
    assert.equal(api.mixed.value, 42)
    assert.equal(new Uint8Array(api.memory.buffer)[base + 3], 42)
    assert.equal(api.table.get(slot - 1)(), 42)
    assert.equal(api.table.get(2 - slot), null)
  }
  for (const [base, slot] of [[65533, 1], [0, 0], [0, 3]]) {
    assert.throws(() => instantiate(base, 1n, slot), WebAssembly.RuntimeError)
  }
}

try {
  for (const source of [scalar, closed, imported]) {
    writeFileSync(input, source)
    rmSync(output, { force: true })
    run("wat2wasm", [...enable, "module.wat", "-o", "module.wasm"])
    check(source)
    for (const compiler of [null, ...guests]) {
      const bytes = compile(compiler, source)
      if (source === scalar) assert.equal(bytes.toString("hex"), compiler ? scalarGuest : scalarNative)
      check(source)
    }
  }
  const previous = readFileSync(output)
  for (const source of invalid) {
    writeFileSync(input, source)
    run("wat2wasm", [...enable, "module.wat", "-o", "bad.wasm"], 1)
    for (const compiler of [null, ...guests]) {
      assert.deepEqual(compile(compiler, source, 2), previous, source)
    }
  }
  console.log("PASS extended constants in C0, C1, C3 and WABT,", invalid.length, "rejections")
} finally {
  rmSync(work, { recursive: true, force: true })
}
