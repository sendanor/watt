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
  }
  console.log("Native WAT and the guest compiler reject invalid separators and preserve prior Wasm.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
