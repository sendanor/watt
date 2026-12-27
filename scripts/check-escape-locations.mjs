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
function add(name, data, id, bad, { reason = "invalid string escape", binding = "$fAX" } = {}) {
  const text = [
    "(module",
    "  ;; Ignored text: \\q 🎵",
    '  (memory 1)',
    `  (; ää 🌍 ;) (data (i32.const 0) "X${data}Z")`,
    `  (func ${binding} (result i32) (i32.const 7))`,
    `  (; ää 🌍 ;) (export "probe" (func $"f${id}X")))`,
    "",
  ].join("\r\n")
  cases.push({ file: name + ".wat", text, bad, reason })
}
add("plain", "\\41", "\\41")
for (const [label, escape, bad] of [["letter", "\\q", "q"], ["hex", "\\4G", "G"], ["unicode", "\\u{4G}", "G"]]) {
  add("data-" + label, escape, "\\41", bad)
  add("id-" + label, "\\41", escape, bad)
}
// The raw control is one byte. Its multibyte neighbour must not be selected.
for (const [label, raw] of [["tab", "\t"], ["vt", "\v"], ["del", "\x7f"]]) {
  const reason = "invalid control byte in string"
  add("data-" + label, raw + "ä", "\\41", raw, { reason })
  add("id-" + label, "\\41", raw + "ö", raw, { reason })
}
// DEL is valid when escaped. Arbitrary data bytes need not decode to UTF-8.
add("escaped-del", "\\7f", "\\7f", null, { binding: '$"f\\7fX"' })
add("recovered", "\\ff", "\\u{41}")

// Decoding a path can fail before the guest compiler receives a module.
// Both diagnostics should still identify the import after the good one.
const prefix = ';; 🌻\r\n(module\r  (import-source "leaf.watt" "f" (func $a (result i32)))\r\n  (; ä 🎼 ;) '
const offset = Buffer.byteLength(prefix)
const pathSpan = { line: 4, column: [...prefix.split("\n").at(-1)].length + 1, start: offset, end: offset + 1 }
const paths = [
  ["bad-path.watt", '"\\ff.watt"'],
  ["truncated-path.watt", '"\\e2\\82.watt"'],
  ["normalized-path.watt", '"\\ff/../leaf.watt"'],
  ["token-path.watt", "i32"],
  ["good-path.watt", '"l\\65af.watt"', true],
]

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  writeFileSync(join(dir, "leaf.watt"), '(module (func (export "f") (result i32) i32.const 3))')
  for (const [file, name, valid] of paths) {
    const text = prefix + '(import-source ' + name + ' "f" (func $b (result i32)))\n' +
      '  (distinct $T i32) (func (export "sum") (result i32) call $a call $b i32.add))'
    writeFileSync(join(dir, file), text)
    run(["check", file], valid ? 0 : 2)
    run(["run", "--wasi", "--root", ".", "compiler.wasm", "--", "check", file, "-o", "checked.wasm"], valid ? 0 : 2)
  }
  for (const { file, text, bad } of cases) {
    writeFileSync(join(dir, file), text)
    const bytes = run(["query", file], bad ? 2 : 0)
    if (!bad) assert.deepEqual(JSON.parse(bytes).diagnostics, [])
  }
  run(["disk", "create", "qa.disk", ...modules, "leaf.watt", ...cases.map(c => c.file), ...paths.map(([file]) => file)])
  const disk = join(dir, "qa.disk")
  const before = readFileSync(disk)
  const commands = cases.map(c => "query " + c.file)
  for (const [file] of paths) commands.push("query " + file)
  // The saved input can see its dependency. The same bytes in an unsaved
  // buffer have no workspace, even with an explicit root.
  const draft = readFileSync(join(dir, "good-path.watt"))
  const inspect = ["query", "--stdin", "draft.watt", "--root", "."]
  const start = draft.indexOf("(import-source")
  for (const command of [inspect, ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", ...inspect]]) {
    const report = JSON.parse(run(command, 0, draft))
    assert.deepEqual(report.diagnostics, [{
      code: "INVALID_SOURCE", message: "source imports require a workspace", file: "draft.watt",
      span: { line: 3, column: 3, start, end: start + 1 },
    }])
    assert.ok(readFileSync(disk).equals(before))
  }
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], 0,
    [...commands, "exit", ""].join("\n"))
  const reports = output.toString().trimEnd().split("\n").map(line => JSON.parse(line))
  assert.equal(reports.length, cases.length + paths.length)
  assert.ok(readFileSync(disk).equals(before))
  for (const [i, [file, , valid]] of paths.entries()) {
    for (const report of [reports[cases.length + i], JSON.parse(run(["query", file]))]) {
      assert.equal(report.file, file)
      const failures = report.diagnostics.filter(d => d.code === "INVALID_SOURCE")
      assert.deepEqual(failures.map(d => d.span), valid ? [] : [pathSpan], file)
    }
  }
  for (const [i, { file, text, bad, reason }] of cases.entries()) {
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
    assert.ok(diagnostics[0].message.endsWith(`compiler: ${reason} near byte ${start}`), file)
  }
  console.log("WATTLE locates invalid escapes and raw control bytes in quoted identifiers and data.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
