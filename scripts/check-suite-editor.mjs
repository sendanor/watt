// Run with Node.js 24 and matching guest modules:
// WATT=... node scripts/check-suite-editor.mjs shell.wasm source.wasm compiler.wasm editor.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm", "editor.wasm"]
assert.equal(process.argv.length, 2 + modules.length, "Supply the shell, source, compiler and editor modules")
const doc = { uri: "untitled:reserve.watt" }
const valid = `(interface $Fuel
  (func $reserve (param $units i32) (param $cost i32) (result i32)))
(test-suite $Ledger
  (target $Fuel)
  (test $reserve $earlier (args 8 2) (expect 6))
  (; 12° 🛶 ;) (test $reserve $later (args 23 5) (expect 18)))
`.replaceAll("\n", "\r\n")
const versions = [
  valid,
  valid.replace("expect 18", "expect 18.5"),
  valid.replace("expect 18", "expect (trap missing-kind)"),
  valid.replace("23 5", "24 5").replace("expect 18", "expect 19"),
]
const sha = data => createHash("sha256").update(data).digest("hex")

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  return `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`
}

function replies(bytes) {
  const messages = []
  while (bytes.length) {
    const end = bytes.indexOf("\r\n\r\n")
    assert.ok(end > 0, "Missing JSON-RPC header")
    const header = bytes.subarray(0, end).toString()
    const size = Number(/^Content-Length: (\d+)$/im.exec(header)?.[1])
    assert.ok(size > 0 && end + 4 + size <= bytes.length, "Invalid frame length")
    messages.push(JSON.parse(bytes.subarray(end + 4, end + 4 + size)))
    bytes = bytes.subarray(end + 4 + size)
  }
  return messages
}

let input = frame("initialize", {}, 0) + frame("initialized", {})
for (const [i, text] of versions.entries()) {
  const textDocument = { ...doc, version: i + 1 }
  input += i === 0
    ? frame("textDocument/didOpen", { textDocument: { ...textDocument, text } })
    : frame("textDocument/didChange", { textDocument, contentChanges: [{ text }] })
  input += frame("watt/query", { textDocument: doc }, i + 1)
}
// A public export name does not bind calls. Both spellings refer to the
// named function, including after an astral character in the editor line.
const calls = { uri: "untitled:units.wat" }
const line = '    (; 🌍 ;) (i32.add (call $inc (i32.const 3)) (call $"in\\63" (i32.const 5)))))'
const text = [
  "(module",
  '  (func (export "inc") (param $seconds i32) (result i32) (i32.const 77))',
  "  ;; Distance.",
  '  (func $"inc" (param $metres i32) (result i32) (local.get $metres))',
  '  (func (export "probe") (result i32)', line,
].join("\r\n")
input += frame("textDocument/didOpen", { textDocument: { ...calls, version: 1, text } })
for (const [i, token] of ["$inc", '$"in\\63"'].entries()) {
  const position = { line: 5, character: line.indexOf(token) + 1 }
  input += frame("textDocument/hover", { textDocument: calls, position }, 5 + i)
}
input += frame("shutdown", {}, 7) + frame("exit")

function verify(messages) {
  const published = messages.filter(m => m.method === "textDocument/publishDiagnostics")
  assert.equal(published.length, versions.length + 1)
  for (const [i, text] of versions.entries()) {
    const report = messages.find(m => m.id === i + 1)?.result
    const update = published[i].params
    assert.equal(report.file, doc.uri)
    assert.equal(update.uri, doc.uri)
    assert.equal(report.revision, sha(text))
    assert.deepEqual(report.symbols.map(s => s.name), ["reserve"])
    if (i === 0 || i === versions.length - 1) {
      assert.deepEqual(report.diagnostics, [], "Valid suite rejected by watt/query")
      assert.deepEqual(update.diagnostics, [], "Valid suite rejected by the editor")
      continue
    }
    const [issue] = report.diagnostics
    assert.deepEqual(report.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.deepEqual(update.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.equal(issue.file, doc.uri)
    // Query counts UTF-8 bytes and scalar columns. LSP counts UTF-16 code units.
    const bytes = Buffer.from(text)
    const { start, end, line, column } = issue.span
    const first = bytes.indexOf("(test $reserve $later")
    assert.ok(first <= start && start < end && end <= bytes.indexOf("\r\n", first) - 1)
    const prefix = offset => bytes.subarray(0, offset).toString().split("\n").at(-1)
    assert.equal(line, 6)
    assert.equal(column, [...prefix(start)].length + 1)
    assert.deepEqual(update.diagnostics[0].range, {
      start: { line: 5, character: prefix(start).length },
      end: { line: 5, character: prefix(end).length },
    })
  }
  assert.equal(published.at(-1).params.uri, calls.uri)
  assert.deepEqual(published.at(-1).params.diagnostics, [])
  for (const id of [5, 6]) {
    const hover = messages.find(m => m.id === id)?.result?.contents.value
    assert.match(hover, /metres/)
    assert.match(hover, /Distance\./)
    assert.doesNotMatch(hover, /seconds/)
  }
  assert.equal(messages.find(m => m.id === 7)?.result, null)
}

const work = mkdtempSync(join(tmpdir(), "watt-suite-editor-"))
function run(args, input) {
  const r = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, input, timeout: 120000 })
  if (r.error) throw r.error
  assert.equal(r.status, 0, r.stderr.toString())
  return r.stdout
}
try {
  modules.forEach((name, i) => copyFileSync(process.argv[2 + i], join(work, name)))
  run(["disk", "create", "qa.disk", ...modules])
  const diskHash = () => sha(readFileSync(join(work, "qa.disk")))
  const before = diskHash()
  verify(replies(run(["lsp"], input)))
  const guest = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", "lsp"], input)
  assert.equal(diskHash(), before, "Editor session changed the disk")
  verify(replies(guest))
  console.log("Both editors accept standalone suites, locate invalid cases and clear diagnostics.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
