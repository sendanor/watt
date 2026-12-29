// Standalone reference only. Neither compiler nor a WATT host is invoked.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { readFileSync } from "node:fs"

const read = file => readFileSync(new URL(file, import.meta.url), "utf8")
const features = ["--enable-memory64", "--enable-multi-memory"]
const page = 65536

function run(tool, args, input, expected = 0) {
  const result = spawnSync(tool, args, { input, timeout: 10000 })
  if (result.error) throw result.error
  assert.equal(result.status, expected, [tool, ...args, result.stderr.toString()].join(" "))
  if (expected) assert.ok(result.stderr.toString().trim())
  return result.stdout
}

function wabt(source, valid) {
  const args = [...features, "-", "-o", "-"]
  if (!valid) {
    run("wat2wasm", args, source, 1)
    // Both binary validators must reject the same module independently.
    args.unshift("--no-check")
  }
  const bytes = run("wat2wasm", args, source)
  run("wasm-validate", [...features, "-"], bytes, valid ? 0 : 1)
  return bytes
}

function assemble(source, valid = true) {
  const bytes = wabt(source, valid)
  assert.equal(WebAssembly.validate(bytes), valid, source)
  return bytes
}

// Do not instantiate these declarations. A smaller host maximum must have
// an explicit implementation-limit diagnostic and a verifiable boundary.
function limits() {
  const spec = 2 ** 48
  const declaration = pages => wabt(`(module (memory i64 0 ${pages}))`, true)
  const bytes = declaration(spec)
  if (WebAssembly.validate(bytes)) {
    new WebAssembly.Module(bytes)
    console.log("V8 accepts the memory64 declaration at the core limit", spec)
    return
  }
  const limited = (input, pages) => {
    assert.equal(WebAssembly.validate(input), false)
    let limit
    assert.throws(() => new WebAssembly.Module(input), error => {
      assert.ok(error instanceof WebAssembly.CompileError)
      const match = /maximum memory size \((\d+) pages\) is larger than implementation limit \((\d+) pages\)/.exec(error.message)
      assert.ok(match, error.message)
      assert.equal(Number(match[1]), pages)
      limit = Number(match[2])
      return true
    })
    return limit
  }
  const limit = limited(bytes, spec)
  assert.ok(Number.isSafeInteger(limit) && limit >= 2 && limit < spec)
  assert.equal(WebAssembly.validate(declaration(limit)), true)
  assert.equal(limited(declaration(limit + 1), limit + 1), limit)
  console.log("WABT accepts", spec, "pages. V8 implementation limit verified at", limit)
}

const instance = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
const image = memory => Buffer.from(new Uint8Array(memory.buffer))

function access() {
  const scalar = assemble(read("../multi-memory/scalar.wat.txt"))
  assert.deepEqual(assemble(read("../multi-memory/zero.wat.txt")), scalar)
  const control = instance(scalar)
  const e = instance(assemble(read("access.wat.txt")))
  assert.equal(control.main(), 42)
  assert.equal(e.main(), 42)
  const before = image(control.bytes)
  assert.equal(before.length, page)
  assert.deepEqual(image(e.bytes), before)
  assert.equal(e.pages(), 1n)
  assert.equal(e.grow(0n), 1n)
  for (const address of [65534n, 1n << 32n, -1n]) {
    assert.throws(() => e.edge(address), WebAssembly.RuntimeError)
    assert.deepEqual(image(e.bytes), before)
  }
  assert.throws(e.far, WebAssembly.RuntimeError)
  assert.deepEqual(image(e.bytes), before)
  assert.equal(e.grow(1n), 1n)
  assert.equal(e.pages(), 2n)
  const grown = Buffer.concat([before, Buffer.alloc(page)])
  assert.deepEqual(image(e.bytes), grown)
  e.edge(65534n)
  grown.writeUInt16LE(0x1234, page - 1)
  assert.deepEqual(image(e.bytes), grown)
  assert.equal(e.grow(1n), -1n)
  assert.equal(e.pages(), 2n)
  assert.deepEqual(image(e.bytes), grown)
}

function mixed() {
  const e = instance(assemble(read("mixed.wat.txt")))
  assert.deepEqual(e.pages(), [1, 1n])
  assert.equal(e.main(), 42)
  e.patch()
  const small = Buffer.alloc(page)
  const wide = Buffer.alloc(page)
  small[5] = wide[10] = 17
  wide[5] = small[10] = 25
  wide.set([170, 187, 170, 187, 7, 7], 12)
  const check = () => {
    assert.deepEqual(image(e.small), small)
    assert.deepEqual(image(e.wide), wide)
  }
  check()
  for (const invoke of [e.badSource, e.badDestination]) {
    assert.throws(invoke, WebAssembly.RuntimeError)
    check()
  }
  assert.deepEqual(e.grow(), [1, 1n])
  const grown = [small, wide].map(bytes => Buffer.concat([bytes, Buffer.alloc(page)]))
  assert.deepEqual([image(e.small), image(e.wide)], grown)
  assert.deepEqual(e.grow(), [-1, -1n])
  assert.deepEqual(e.pages(), [2, 2n])
  assert.deepEqual([image(e.small), image(e.wide)], grown)
}

console.log("Node", process.version, "V8", process.versions.v8,
  "WABT", run("wat2wasm", ["--version"]).toString().trim())
access()
mixed()
limits()
const invalid = read("invalid.txt").split(/\r?\n/).filter(line => line && !line.startsWith(";;"))
assert.equal(invalid.length, 13)
for (const source of invalid) {
  try {
    assemble(source, false)
  } catch (error) {
    throw new Error("Invalid module check failed for " + source, { cause: error })
  }
}
console.log("PASS memory64 reference, memory32 control, mixed copies, growth, traps and", invalid.length, "rejections")
