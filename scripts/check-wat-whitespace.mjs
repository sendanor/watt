// WATT=... node scripts/check-wat-whitespace.mjs compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const compiler = new WebAssembly.Module(readFileSync(process.argv[2]))
const dir = mkdtempSync(join(tmpdir(), "watt-whitespace-"))
const args = ["build", "probe.wat", "-o", "probe.wasm"]
const output = join(dir, "probe.wasm")

function native() {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, encoding: "utf8", timeout: 30000 })
  if (result.error) throw result.error
  return result
}

function guest() {
  const log = join(dir, "stderr")
  const stderr = openSync(log, "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", ...args], preopens: { "/home": dir },
      returnOnExit: true, stderr,
    })
    const status = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    return { status, stderr: readFileSync(log, "utf8") }
  } finally {
    closeSync(stderr)
  }
}

// Include a multibyte comment before the separator, but keep the native
// diagnostic's display column independent of Unicode display width.
const line = '  (func (export "probe") (result i32) i32.const'
const prefix = "(module ;; ää 🌍\r\n" + line
const controls = "\0\v\f\x1f"
function source(separator, value) {
  writeFileSync(join(dir, "probe.wat"), prefix + separator + value + "))\r\n")
}

// Two adjacent strings form a single reserved token. A block comment
// separates them as effectively as a space, even with no surrounding padding.
function checkStrings(compile, previous, left, right, inspect) {
  let valid
  for (const gap of [" ", "(; gap ;)"]) {
    writeFileSync(join(dir, "probe.wat"), left + gap + right)
    const { status, stderr } = compile()
    assert.equal(status, 0, stderr)
    const bytes = readFileSync(output)
    valid ??= bytes
    assert.deepEqual(bytes, valid)
  }
  inspect(new WebAssembly.Module(valid))
  // Restore a distinct, working file so rewriting equivalent bytes cannot pass.
  writeFileSync(output, previous)
  writeFileSync(join(dir, "probe.wat"), left + right)
  const { status, stderr } = compile()
  assert.equal(status, 2, compile.name + " accepted " + left + right)
  if (compile === guest) {
    assert.match(stderr, new RegExp("near byte " + Buffer.byteLength(left) + "\\b"))
  }
  assert.deepEqual(readFileSync(output), previous)
}

// A dollar sign needs at least one idchar. The same bytes that are
// reserved in a bare name can be part of a quoted UTF-8 identifier.
function checkIdentifiers(compile, previous) {
  const punctuation = "$a!#$%&'*+-./:<=>?@\\^_\x60|~"
  const valid = ["$id", "$$", punctuation, '$"säde"', '$"s\\c3\\a4de"',
    '$"a,b"', '$"a[b]"', '$"a{b}"', '$"a\\7fb"']
  const invalid = ["$", "$säde", "$a,b", "$a[b]", "$a{b}", "$a\x7fb"]
  for (const id of [...valid, ...invalid]) {
    const bad = invalid.includes(id)
    const text = "(module (func " + id + " (result i32) i32.const 7)" +
      ' (func (export "probe") (result i32) call ' + id + "))"
    writeFileSync(join(dir, "probe.wat"), text)
    writeFileSync(output, previous)
    const { status, stderr } = compile()
    const label = compile.name + " " + JSON.stringify(id)
    assert.equal(status, bad ? 2 : 0, label + "\n" + stderr)
    const bytes = readFileSync(output)
    if (bad) {
      assert.ok(stderr.length, label)
      assert.deepEqual(bytes, previous, label)
    } else {
      assert.notDeepEqual(bytes, previous, label)
      assert.equal(new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.probe(), 7, label)
    }
  }
}

// A numeric memarg is one keyword with an unsigned suffix. Underscores
// separate digits in either radix. Text inside strings must stay literal.
function checkNumericMemargs(compile, previous) {
  const valid = ["offset=16 align=2", "offset=1_6 align=2", "offset=0x1_0 align=2",
    "offset=16 align=0_2", "offset=16 align=0x0_2"]
  const invalid = ["offset=+16", "align=+4", "offset=0x+10", "align=0x+4",
    "offset=_16", "offset=1__6", "align=4_", "offset=0x_10", "offset=4_294_967_296"]
  const literal = "offset=1_6 align=+4"
  let reference
  for (const attr of [...valid, ...invalid]) {
    const text = `(module ;; 🌍 offset=+16
  (memory (export "memory") 1)
  (data (i32.const 32) "${literal}")
  (func (export "probe") (result i32)
    (i32.store ${attr} (i32.const 0) (i32.const 7))
    i32.const 0 i32.load ${attr}))
`.replaceAll("\n", "\r\n")
    writeFileSync(join(dir, "probe.wat"), text)
    writeFileSync(output, previous)
    const { status, stderr } = compile()
    const label = compile.name + " " + attr
    const bytes = readFileSync(output)
    if (invalid.includes(attr)) {
      assert.equal(status, 2, label)
      assert.ok(stderr.length, label)
      if (compile === native && attr.includes("+"))
        assert.ok(stderr.includes(`(i32.store ${attr}`), label + "\n" + stderr)
      assert.deepEqual(bytes, previous, label)
    } else {
      assert.equal(status, 0, label + "\n" + stderr)
      reference ??= bytes
      assert.deepEqual(bytes, reference, label)
      // The non-default alignment must survive even on an aligned address.
      assert.ok(bytes.includes(Buffer.from([0x36, 1, 16])), label)
      assert.ok(bytes.includes(Buffer.from([0x28, 1, 16])), label)
      const { memory, probe } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
      assert.equal(probe(), 7, label)
      assert.equal(new DataView(memory.buffer).getInt32(16, true), 7, label)
      assert.equal(Buffer.from(memory.buffer, 32, literal.length).toString(), literal, label)
    }
  }
}

try {
  for (const compile of [native, guest]) {
    let good
    for (const separator of [" ", "\t", "\n", "\r", "(;" + controls + ";)"]) {
      source(separator, 7)
      const { status, stderr } = compile()
      assert.equal(status, 0, stderr)
      const bytes = readFileSync(output)
      good ??= bytes
      assert.deepEqual(bytes, good)
    }
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(good)).exports.probe(), 7)
    for (const separator of controls) {
      // If the scanner accepts the separator, it would publish a different module.
      source(separator, 8)
      const { status, stderr } = compile()
      const label = compile.name + " " + JSON.stringify(separator)
      assert.equal(status, 2, label)
      if (compile === native) {
        assert.match(stderr, new RegExp(":2:" + (line.length + 1) + "\\b"), label)
      } else {
        assert.match(stderr, new RegExp("compiler: invalid whitespace near byte " + Buffer.byteLength(prefix) + "\\b"), label)
      }
      assert.deepEqual(readFileSync(output), good, label)
    }
    checkStrings(compile, good, '(module (memory (export "m") 1) (data (i32.const 0) "A"', '"B"))', mod => {
      const { m } = new WebAssembly.Instance(mod).exports
      assert.equal(Buffer.from(m.buffer, 0, 2).toString(), "AB")
    })
    checkStrings(compile, good, '(module (import "env"', '"tick" (func (result i32))))', mod => {
      assert.deepEqual(WebAssembly.Module.imports(mod), [{ module: "env", name: "tick", kind: "function" }])
    })
    checkIdentifiers(compile, good)
    checkNumericMemargs(compile, good)
  }
  console.log("Native WAT and the guest compiler reject invalid separators and preserve prior Wasm.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
