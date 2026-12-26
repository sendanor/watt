// WATT=... node scripts/check-escape-locations.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5, "Supply the shell, source and compiler modules")
const dir = mkdtempSync(join(tmpdir(), "watt-escapes-"))

function run(args, status = 0, input) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, `${args.join(" ")}\n${result.stderr}`)
  if (status) {
    assert.equal(result.stdout.length, 0)
    assert.ok(result.stderr.length)
  }
  return result.stdout
}

// A second escape-looking sequence in a comment must not affect the location.
// The wide text also separates UTF-8 byte offsets from scalar columns.
const cases = []
function add(name, data, id, bad) {
  const text = [
    "(module",
    "  ;; Ignored text: \\q 🎵",
    '  (memory 1)',
    `  (; ää 🌍 ;) (data (i32.const 0) "X${data}Z")`,
    "  (func $fAX (result i32) (i32.const 7))",
    `  (; ää 🌍 ;) (export "probe" (func $"f${id}X")))`,
    "",
  ].join("\r\n")
  cases.push({ file: name + ".wat", text, bad })
}
add("plain", "\\41", "\\41")
for (const [label, escape, bad] of [["letter", "\\q", "q"], ["hex", "\\4G", "G"], ["unicode", "\\u{4G}", "G"]]) {
  add("data-" + label, escape, "\\41", bad)
  add("id-" + label, "\\41", escape, bad)
}
// Arbitrary data bytes are valid. A quoted identifier decodes to UTF-8.
add("recovered", "\\ff", "\\u{41}")

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  for (const { file, text, bad } of cases) {
    writeFileSync(join(dir, file), text)
    const bytes = run(["query", file], bad ? 2 : 0)
    if (!bad) assert.deepEqual(JSON.parse(bytes).diagnostics, [])
  }
  run(["disk", "create", "qa.disk", ...modules, ...cases.map(c => c.file)])
  const disk = join(dir, "qa.disk")
  const before = readFileSync(disk)
  const commands = cases.map(c => "query " + c.file)
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], 0,
    [...commands, "exit", ""].join("\n"))
  const reports = output.toString().trimEnd().split("\n").map(line => JSON.parse(line))
  assert.equal(reports.length, cases.length)
  assert.ok(readFileSync(disk).equals(before))
  for (const [i, { file, text, bad }] of cases.entries()) {
    const { diagnostics, symbols } = reports[i]
    assert.equal(reports[i].file, file)
    if (!bad) {
      assert.deepEqual(diagnostics, [])
      assert.deepEqual(symbols[0].exports, ["probe"])
      continue
    }
    const prefix = text.slice(0, text.lastIndexOf(bad))
    const lines = prefix.split("\n")
    const start = Buffer.byteLength(prefix)
    assert.deepEqual(diagnostics.map(d => d.code), ["INVALID_SOURCE"], file)
    assert.deepEqual(diagnostics[0].span, {
      line: lines.length, column: [...lines.at(-1)].length + 1, start, end: start + 1,
    }, file)
    assert.ok(diagnostics[0].message.endsWith(`compiler: invalid string escape near byte ${start}`), file)
  }
  console.log("WATTLE highlights invalid escape digits in quoted identifiers and data.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
