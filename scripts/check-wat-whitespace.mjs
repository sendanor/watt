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
  }
  console.log("Native WAT and the guest compiler reject invalid separators and preserve prior Wasm.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
