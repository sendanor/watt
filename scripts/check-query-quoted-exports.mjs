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
function run(args, input) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, timeout: 60000 })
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
  '  (export "control" (func $speed2))',
  "  ;; Measure the radius.",
  '  (; yö 🚀 ;) (func $"säde" (result i32) (i32.const 11))',
  '  (export "radius" (func $"s\\c3\\a4\\u{64}e")))',
  "",
]
const source = Buffer.from(lines.join("\r\n"))
const missing = Buffer.from(source.toString().replace('$"speed"', '$"speed3"'))
const expected = [["velocity", 5], ["distance", 7], ["control", 9], ["radius", 11]]
const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  writeFileSync(join(dir, "names.wat"), source)
  writeFileSync(join(dir, "missing.wat"), missing)
  run(["disk", "create", "qa.disk", ...modules, "names.wat", "missing.wat"])
  run(["build", "names.wat", "-o", "native.wasm"])
  run([...guest, "build", "names.wat", "guest.wasm"])
  for (const bytes of [read("native.wasm"), run(["disk", "cat", "qa.disk", "guest.wasm"])]) {
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
    for (const [name, value] of expected) assert.equal(exports[name](), value)
  }

  const before = read("qa.disk")
  // Use one real shell session for all queries, including recovery after an invalid source.
  const commands = ["query names.wat", "query missing.wat", "query names.wat --symbol velocity",
    "query names.wat --symbol distance"]
  const native = commands.map(command => JSON.parse(run(command.split(" "))))
  const output = run(guest.slice(0, -1), [...commands, "exit", ""].join("\n"))
  const shared = output.toString().trimEnd().split("\n").map(line => JSON.parse(line))
  for (const [snapshot, invalid, ...selected] of [native, shared]) {
    assert.deepEqual(snapshot.diagnostics, [])
    assert.deepEqual(snapshot.symbols.map(s => s.exports), expected.map(([name]) => [name]))
    for (const i of expected.keys()) {
      const symbol = snapshot.symbols[i]
      const line = 3 + 3 * i
      const text = lines[line - 1]
      const prefix = text.slice(0, text.indexOf("(func"))
      const start = source.indexOf(text) + Buffer.byteLength(prefix)
      const end = source.indexOf(text) + Buffer.byteLength(text)
      assert.deepEqual(symbol.span, { line, column: [...prefix].length + 1, start, end })
      if (i < 2) assert.deepEqual(selected[i].symbols, [symbol])
    }
    assert.deepEqual(invalid.symbols[0].exports, [])
    assert.deepEqual(invalid.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    const start = missing.indexOf('$"speed3"')
    assert.deepEqual(invalid.diagnostics[0].span, { line: 4, column: 28, start, end: start + 1 })
  }
  assert.deepEqual(read("names.wat"), source)
  assert.deepEqual(read("missing.wat"), missing)
  assert.ok(read("qa.disk").equals(before), "query modified the disk")
  console.log("Both query routes resolve standalone exports across quoted identifier spellings.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
