// Compare the named immediates with literal WAT and the memory32 execution rules.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const watt = resolve(process.env.WATT || "target/debug/watt")
const compiler = resolve(process.argv[2])
const work = mkdtempSync(join(tmpdir(), "watt-field-memargs-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}
const words = (prefix, count) => Array.from({ length: count }, (_, n) =>
  `  (field $${prefix}${n} i64)`).join("\n")
const layout = `(record $Coast
${words("before", 59)}
  (field $bores i64)
${words("after", 4)})`
const offset = "offset=(offsetof $Coast $bores)"
const source = `(module
  (memory (export "memory") 1)
  ${layout}
  (func (export "size") (result i32) (sizeof $Coast))
  (func (export "offset") (result i32) (offsetof $Coast $bores))
  (func (export "read") (param $site i32) (result i64)
    (i64.load ${offset} (local.get $site)))
  (func (export "write") (param $site i32) (param $value i64)
    local.get $site local.get $value i64.store ${offset})
  (func (export "read_unaligned") (param $site i32) (result i64)
    (i64.load ${offset} align=1 (local.get $site)))
  (func (export "write_unaligned") (param $site i32) (param $value i64)
    (i64.store ${offset} align=1 (local.get $site) (local.get $value))))`
const typedLiteral = source.replaceAll(offset, "offset=472")
const rawLiteral = typedLiteral.replace(layout, "")
  .replace("(sizeof $Coast)", "i32.const 512")
  .replace("(offsetof $Coast $bores)", "i32.const 472")

function run(expected, args) {
  const result = spawnSync(watt, args, { cwd: work, env: defaultHostEnv, timeout: 60000 })
  if (result.error) throw result.error
  const diagnostic = result.stderr.toString()
  assert.equal(result.status, expected, args.join(" ") + "\n" + diagnostic)
  return diagnostic
}

function exercise(bytes) {
  for (const instruction of ["2903d803", "3703d803", "2900d803", "3700d803"]) {
    assert(bytes.includes(Buffer.from(instruction, "hex")), instruction)
  }
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
  const { memory, read, write, read_unaligned, write_unaligned } = exports
  assert.equal(exports.size(), 512)
  assert.equal(exports.offset(), 472)
  const data = new DataView(memory.buffer)
  const value = 0x0807060504030201n
  for (const [site, load, store] of [[0, read, write], [9, read_unaligned, write_unaligned],
    [65056, read, write]]) {
    store(site, value)
    assert.equal(load(site), value)
    assert.equal(data.getBigUint64(site + 472, true), value)
  }
  const before = Buffer.from(memory.buffer.slice(0))
  for (const site of [-472, 65057]) {
    assert.throws(() => read(site), WebAssembly.RuntimeError)
    assert.throws(() => write(site, 0n), WebAssembly.RuntimeError)
  }
  assert.deepEqual(Buffer.from(memory.buffer), before)
}

try {
  copyFileSync(compiler, join(work, "compiler.wasm"))
  for (const [name, text] of [["named.watt", source], ["typed.watt", typedLiteral], ["raw.wat", rawLiteral]]) {
    writeFileSync(join(work, name), text)
  }
  for (const route of [[], ["run", "--wasi", "--root", ".", "compiler.wasm", "--"]]) {
    for (const name of ["named.watt", "typed.watt", "raw.wat"]) {
      run(0, [...route, "build", name, "-o", name + ".wasm"])
    }
    const bytes = readFileSync(join(work, "named.watt.wasm"))
    assert.deepEqual(bytes, readFileSync(join(work, "typed.watt.wasm")))
    exercise(bytes)
    exercise(readFileSync(join(work, "raw.wat.wasm")))
    for (const [text, diagnostic] of [
      [source.replace(offset, "offset=(offsetof $Coast $absent)"), /UNKNOWN_FIELD/],
      [source.replace(offset, "offset=(offsetof $Absent $bores)"), /near byte/],
      [source.replace("(i64.load " + offset, "(f64.load " + offset), /TYPE_MISMATCH/],
      [source.replace("(i64.load " + offset, "(i64.load32_u " + offset), /TYPE_MISMATCH/],
      [source.replace("(field $bores i64)", "(field $bores (readonly i64))"), /READONLY_WRITE/],
      [source.replace(offset, "offset=(i32.const 472)"), /near byte/],
      [source.replace(offset, offset + " align=16"), /near byte/],
    ]) {
      writeFileSync(join(work, "invalid.watt"), text)
      const error = run(2, [...route, "build", "invalid.watt", "-o", "named.watt.wasm"])
      assert.match(error, /invalid\.watt/)
      assert.match(error, diagnostic)
      assert.deepEqual(readFileSync(join(work, "named.watt.wasm")), bytes)
    }
  }
  console.log("PASS named load/store memargs preserve bytes and memory32 traps")
} finally {
  rmSync(work, { recursive: true, force: true })
}
