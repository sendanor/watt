// Run with Node 24 and a locally built C3: node tests/field-offset-qa.mjs C3.wasm
// Check field movement, source positions and the difference between a memory
// immediate and an explicit wrapping i32.add. No application sources required.
import assert from "node:assert/strict"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"

const compiler = new WebAssembly.Module(readFileSync(process.argv[2]))
const root = mkdtempSync(join(tmpdir(), "field-offset-qa-"))
const output = join(root, "probe.wasm")
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(root, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

function compile(text, failure) {
  writeFileSync(join(root, "probe.watt"), text)
  const log = join(root, "diagnostic")
  const previous = failure && readFileSync(output)
  const stderr = openSync(log, "w")
  let status
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", "build", "probe.watt", "-o", "probe.wasm"],
      preopens: { "/home": root }, stderr, returnOnExit: true,
    })
    status = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
  } finally {
    closeSync(stderr)
  }
  const diagnostic = readFileSync(log, "utf8")
  assert.equal(status, failure ? 2 : 0, diagnostic)
  const bytes = readFileSync(output)
  if (failure) {
    const index = text.indexOf(failure.token, text.indexOf("i64.load"))
    assert.ok(index >= 0)
    const offset = Buffer.byteLength(text.slice(0, index))
    assert.ok(diagnostic.includes("probe.watt") && diagnostic.includes(failure.code), diagnostic)
    assert.equal(Number(diagnostic.match(/near byte (\d+)/)?.[1]), offset, diagnostic)
    assert.deepEqual(bytes, previous)
  }
  return bytes
}

// 464 bytes followed by a four-byte field require four bytes of padding.
// Adding the optional word moves the i64 field by eight, not four.
const prefix = Array.from({ length: 58 }, (_, i) => "(field $q" + i + " i64)").join("\n")
const field = "offset=(offsetof $Layout $mask)"
const layout = "(record $Layout " + prefix + " (field $state i32) (field $mask i64))"
const source = '(module\n  ;; UTF-8 ▸ check byte locations\n  (memory (export "memory") 1)\n  ' + layout + '\n' +
  '  (func (export "read") (param $p i32) (result i64)\n' +
  '    (i64.load ' + field + ' (local.get $p)))\n' +
  '  (func (export "write") (param $p i32) (param $v i64)\n' +
  '    local.get $p local.get $v i64.store ' + field + ' align=2))\n'
const raw = source.replace(layout, "").replaceAll(field, "offset=472")
const wrapping = raw.replace("offset=472 (local.get $p)", "(i32.add (local.get $p) (i32.const 472))")
  .replace("local.get $p local.get $v i64.store offset=472", "local.get $p i32.const 472 i32.add local.get $v i64.store")
const load = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports

try {
  const value = 1n << 19n
  const localChecks = []
  for (const [offset, extra, encoded] of [[472, "", "d803"], [480, "(field $stamp i64)", "e003"]]) {
    const text = source.replace("(field $mask", extra + "(field $mask")
    const bytes = compile(text)
    const immediate = "offset=" + offset
    assert.deepEqual(bytes, compile(text.replaceAll(field, immediate)))
    const plain = compile(raw.replaceAll("offset=472", immediate))
    localChecks.push([offset, bytes, plain])
    // Include local references and end so a matching immediate in data is insufficient.
    assert.ok(bytes.includes(Buffer.from("20002903" + encoded + "0b", "hex")))
    assert.ok(bytes.includes(Buffer.from("200020013701" + encoded + "0b", "hex")))
    const api = load(bytes)
    const memory = new Uint8Array(api.memory.buffer)
    const expected = memory.slice()
    for (const base of [1, 512, memory.length - offset - 8]) {
      api.write(base, value)
      expected[base + offset + 2] = 8
      assert.equal(api.read(base), value)
      assert.deepEqual(memory, expected)
    }
    for (const base of [-offset, memory.length - offset - 7]) {
      assert.throws(() => api.read(base), WebAssembly.RuntimeError)
      assert.throws(() => api.write(base, 42n), WebAssembly.RuntimeError)
      assert.deepEqual(memory, expected)
    }
  }
  const wrap = load(compile(wrapping))
  wrap.write(-472, value)
  assert.equal(new DataView(wrap.memory.buffer).getBigInt64(0, true), value)
  assert.equal(wrap.read(-472), value)

  compile(source)
  for (const [text, token, code] of [
    [source.replace(field, "offset=(offsetof $Layout $lost)"), "$lost", "UNKNOWN_FIELD"],
    [source.replace(field, "offset=(offsetof $Layout $state)"), "$state", "TYPE_MISMATCH"],
    [source.replace("i64.store " + field, "i64.store offset=(offsetof $Layout $state)"), "$state", "TYPE_MISMATCH"],
    [source.replace(field, field + " offset=0"), "offset=0", "invalid"],
    [source.replace(field, "offset=0 " + field), field, "invalid"],
    [source.replace(field, field + " align=16"), "align=16", "invalid"],
  ]) compile(text, { token, code })
  console.log("PASS field movement, literal bytes, wrap control, traps and diagnostic positions")
  for (const [offset, named, plain] of localChecks) {
    assert.ok(named.equals(plain),
      "offset " + offset + ": named module " + named.length + " bytes, raw WAT " + plain.length)
  }
  console.log("PASS raw WAT and named modules are byte-identical")

  // A specialization borrows a template body. The next declaration after
  // the specialization need not be adjacent to that body in token storage.
  const identity = '(generic $id (param $T scalar) (func $id (param $x $T) (result $T) local.get 0))'
  const instance = '(specialize $id64 $id i64)'
  const expose = '(export "id" (func $id64))'
  const single = "(module (memory 1) " + identity + " " + instance + " " + expose + ")"
  const ordinary = '(module (memory 1) (func $id64 (param $x i64) (result i64) local.get 0) ' + expose + ')'
  assert.deepEqual(compile(single), compile(ordinary))

  // A later template needs scratch. It must not be attributed to $id.
  const reader = '(generic $read (param $U scalar) ' +
    '(func $read (param $p i32) (param $unused $U) (result i32) ' +
    '(with-object $row $R 12 8 (result i32) ' +
    '(record.get $R $item (object.addr $row (local.get $p))))))'
  const mixed = '(module (memory (export "memory") 1) (record $R (field $item i32)) ' +
    [identity, reader, instance, '(specialize $read32 $read i32)', expose,
      '(export "read" (func $read32))'].join(" ") + ')'
  const bytes = compile(mixed)
  assert.deepEqual(bytes, compile(mixed.replace(identity, "").replace(instance,
    '(func $id64 (param $x i64) (result i64) local.get 0)')))
  const api = load(bytes)
  assert.equal(api.id(1n << 45n), 1n << 45n)
  new DataView(api.memory.buffer).setInt32(16, 73, true)
  assert.equal(api.read(4, 17), 73)
  for (const n of [-1, 5]) assert.throws(() => api.read(n, 17), WebAssembly.RuntimeError)
  console.log("PASS specialization boundaries and checked dynamic borrow")
} finally {
  rmSync(root, { recursive: true, force: true })
}
