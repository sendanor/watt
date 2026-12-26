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
  (func (export "alignment") (result i32) (alignof $Coast))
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
const explicitLayout = "(record $Coast (size 512) (field $bores i64 offset=472))"
const explicit = source.replace(layout, explicitLayout)
const fixedBorrow = `(module
  (memory (export "memory") 1)
  ${explicitLayout}
  (func (export "read") (param $offset i32) (result i64)
    (with-object $coast $Coast 0 1024 (result i64)
      (record.get $Coast $bores (object.addr $coast (local.get $offset))))))`
const rawLiteral = typedLiteral.replace(layout, "")
  .replace("(sizeof $Coast)", "i32.const 512")
  .replace("(alignof $Coast)", "i32.const 8")
  .replace("(offsetof $Coast $bores)", "i32.const 472")
const borrows = `(module
  (memory (export "memory") 1)
  (record $R (field $x i32))
  (global $calls (export "calls") (mut i32) (i32.const 0))
  (func $offset (param $value i32) (result i32)
    global.get $calls i32.const 1 i32.add global.set $calls
    local.get $value)
  (func (export "dynamic") (param $offset i32) (result i32)
    (local $saved i32)
    (value $captured i32
      (with-object $r $R 64 8 (result i32)
        (record.get $R $x (object.addr $r (call $offset (local.get $offset))))))
    (local.set $saved (i32.const 11))
    (i32.add (local.get $saved) (value.get $captured 0)))
  (func (export "store") (param $offset i32) (param $value i32)
    (with-object $r $R 64 8
      local.get $offset call $offset object.addr $r
      local.get $value record.set $R $x))
  (func (export "object.addr") (param $object.addr i32) (result i32)
    (with-object $r $R 64 8 (result i32)
      (i32.add (local.get $object.addr) (record.get $R $x (object.at $r 4))))))`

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
  assert.equal(exports.alignment(), 8)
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

function exerciseBorrows(bytes) {
  const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
  const { memory, calls, dynamic, store } = exports
  const data = new DataView(memory.buffer)
  store(0, 20)
  store(4, 31)
  assert.equal(data.getInt32(64, true), 20)
  assert.equal(data.getInt32(68, true), 31)
  assert.equal(dynamic(0), 31)
  assert.equal(dynamic(4), 42)
  assert.equal(exports["object.addr"](9), 40)
  assert.equal(calls.value, 4)
  const before = Buffer.from(memory.buffer.slice(0))
  for (const offset of [-1, 5]) {
    assert.throws(() => store(offset, 99), WebAssembly.RuntimeError)
    assert.throws(() => dynamic(offset), WebAssembly.RuntimeError)
  }
  assert.equal(calls.value, 8)
  assert.deepEqual(Buffer.from(memory.buffer), before)
}

try {
  copyFileSync(compiler, join(work, "compiler.wasm"))
  const inputs = [
    ["named.watt", source], ["typed.watt", typedLiteral],
    ["explicit.watt", explicit], ["raw.wat", rawLiteral],
  ]
  for (const [name, text] of inputs) {
    writeFileSync(join(work, name), text)
  }
  writeFileSync(join(work, "borrows.watt"), borrows)
  writeFileSync(join(work, "fixed-borrow.watt"), fixedBorrow)
  for (const route of [[], ["run", "--wasi", "--root", ".", "compiler.wasm", "--"]]) {
    for (const [name] of inputs) {
      run(0, [...route, "build", name, "-o", name + ".wasm"])
    }
    const bytes = readFileSync(join(work, "named.watt.wasm"))
    assert.deepEqual(bytes, readFileSync(join(work, "typed.watt.wasm")))
    assert.deepEqual(bytes, readFileSync(join(work, "explicit.watt.wasm")))
    const raw = readFileSync(join(work, "raw.wat.wasm"))
    if (route.length) assert.deepEqual(bytes, raw)
    exercise(bytes)
    exercise(raw)
    run(0, [...route, "build", "borrows.watt", "-o", "borrows.wasm"])
    exerciseBorrows(readFileSync(join(work, "borrows.wasm")))
    run(0, [...route, "build", "fixed-borrow.watt", "-o", "fixed-borrow.wasm"])
    const fixedModule = new WebAssembly.Module(readFileSync(join(work, "fixed-borrow.wasm")))
    const { memory, read } = new WebAssembly.Instance(fixedModule).exports
    const data = new DataView(memory.buffer)
    data.setBigInt64(472, 11n, true)
    data.setBigInt64(984, 22n, true)
    assert.equal(read(0), 11n)
    assert.equal(read(512), 22n)
    for (const address of [-1, 513]) {
      assert.throws(() => read(address), WebAssembly.RuntimeError)
    }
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
