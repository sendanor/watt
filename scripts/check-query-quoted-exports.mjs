// WATT=... node scripts/check-query-quoted-exports.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5, "Supply the shell, source and compiler modules")
const dir = mkdtempSync(join(tmpdir(), "watt-quoted-exports-"))
const read = file => readFileSync(join(dir, file))
function run(args) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, `${args.join(" ")}\n${result.stderr}`)
  return result.stdout
}

// Identifier spelling can change at the use site. Keep the third reference
// unchanged to detect accidental reassignment by ordinal or prefix.
const lines = [
  "(module",
  "  ;; Speed in m/s 🛰️",
  '  (func $speed (result i32) (i32.const 5))',
  '  (export "velocity" (func $"speed"))',
  "  ;; Range in metres.",
  '  (func $"range" (result i32) (i32.const 7))',
  '  (export "distance" (func $range))',
  "  ;; Independent calibration.",
  '  (func $speed2 (result i32) (i32.const 9))',
  '  (export "control" (func $speed2)))',
  "",
]
const source = Buffer.from(lines.join("\r\n"))
const expected = [["velocity", 5], ["distance", 7], ["control", 9]]
const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  writeFileSync(join(dir, "names.wat"), source)
  run(["disk", "create", "qa.disk", ...modules, "names.wat"])
  run(["build", "names.wat", "-o", "native.wasm"])
  run([...guest, "build", "names.wat", "guest.wasm"])
  for (const bytes of [read("native.wasm"), run(["disk", "cat", "qa.disk", "guest.wasm"])]) {
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
    for (const [name, value] of expected) assert.equal(exports[name](), value)
  }

  const before = read("qa.disk")
  for (const route of [[], guest]) {
    const query = (...options) => JSON.parse(run([...route, "query", "names.wat", ...options]))
    const snapshot = query()
    assert.deepEqual(snapshot.diagnostics, [])
    assert.deepEqual(snapshot.symbols.map(s => s.exports), expected.map(([name]) => [name]))
    for (const [i, [name]] of expected.entries()) {
      const symbol = snapshot.symbols[i]
      const { start, end } = symbol.span
      assert.equal(source.subarray(start, end).toString(), lines[2 + 3 * i].trim())
      if (i < 2) assert.deepEqual(query("--symbol", name).symbols, [symbol])
    }
  }
  assert.deepEqual(read("names.wat"), source)
  assert.ok(read("qa.disk").equals(before), "query modified the disk")
  console.log("Both query routes resolve standalone exports across quoted identifier spellings.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
