// WATT=... node scripts/check-cr-positions.mjs shell.wasm source.wasm compiler.wasm editor.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm", "editor.wasm"]
assert.equal(process.argv.length, modules.length + 2)
const doc = { uri: "untitled:Locations.watt" }
const sha = bytes => createHash("sha256").update(bytes).digest("hex")

// Split the first CRLF across the 256-byte position index checkpoint.
// The globe on line three occupies four UTF-8 bytes but only two UTF-16 units.
const indent = "  (; 🌍 ;) "
const unresolved = '(func $probe (export "probe") (result i32) call $absent)'
const versions = ["\n", "\r\n", "\r", "\r"].map((newline, i) => {
  const prefix = "(module".padEnd(255) + newline + "  (distinct $Sample i32)" + newline
  const body = i === 3 ? unresolved.replace("call $absent", "i32.const 5") : unresolved
  return { text: prefix + indent + body + newline + ")" + newline, body, prefix }
})

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  return "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body
}

let input = frame("initialize", {}, 0) + frame("initialized", {})
for (const [i, { text }] of versions.entries()) {
  const textDocument = { ...doc, version: i + 1 }
  input += i === 0
    ? frame("textDocument/didOpen", { textDocument: { ...textDocument, text } })
    : frame("textDocument/didChange", { textDocument, contentChanges: [{ text }] })
  input += frame("watt/query", { textDocument: doc }, 3 * i + 1)
  input += frame("textDocument/documentSymbol", { textDocument: doc }, 3 * i + 2)
  input += frame("textDocument/hover", {
    textDocument: doc, position: { line: 2, character: indent.length + 9 },
  }, 3 * i + 3)
}
input += frame("shutdown", {}, 99) + frame("exit")

function verify(bytes, route) {
  const reports = new Map()
  const published = []
  while (bytes.length) {
    const end = bytes.indexOf("\r\n\r\n")
    assert.ok(end > 0)
    const length = Number(/^Content-Length: (\d+)$/im.exec(bytes.subarray(0, end).toString())?.[1])
    assert.ok(length > 0 && end + 4 + length <= bytes.length)
    const packet = JSON.parse(bytes.subarray(end + 4, end + 4 + length))
    bytes = bytes.subarray(end + 4 + length)
    if (packet.method === "textDocument/publishDiagnostics") published.push(packet.params.diagnostics)
    if (packet.id !== undefined) reports.set(packet.id, packet.result)
  }
  assert.equal(published.length, versions.length)
  for (const [i, { text, prefix, body }] of versions.entries()) {
    const label = route + " revision " + (i + 1)
    const query = reports.get(3 * i + 1)
    const symbols = reports.get(3 * i + 2)
    const hover = reports.get(3 * i + 3)
    const span = (before, token) => {
      const start = Buffer.byteLength(prefix + before)
      return { line: 3, column: [...before].length + 1, start, end: start + Buffer.byteLength(token) }
    }
    const range = (before, token) => ({
      start: { line: 2, character: before.length },
      end: { line: 2, character: before.length + token.length },
    })
    assert.equal(query.revision, sha(text), label)
    assert.deepEqual(query.symbols[0].span, span(indent, body), label)
    assert.deepEqual(symbols[0].range, range(indent, body), label)
    assert.match(hover?.contents.value ?? "", /probe/, label)
    if (body === unresolved) {
      const before = indent + body.slice(0, body.indexOf("$absent"))
      assert.deepEqual(query.diagnostics.map(d => d.code), ["INVALID_SOURCE"], label)
      assert.deepEqual(query.diagnostics[0].span, span(before, "$"), label)
      assert.deepEqual(published[i].map(d => d.range), [range(before, "$")], label)
    } else {
      assert.deepEqual(query.diagnostics, [], label)
      assert.deepEqual(published[i], [], label)
    }
  }
  assert.equal(reports.get(99), null)
}

const dir = mkdtempSync(join(tmpdir(), "watt-cr-positions-"))
function run(args, input) {
  const r = spawnSync(cli, args, { cwd: dir, input, env: defaultHostEnv, timeout: 90000 })
  if (r.error) throw r.error
  assert.equal(r.status, 0, r.stderr.toString())
  return r.stdout
}
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  run(["disk", "create", "qa.disk", ...modules])
  const disk = join(dir, "qa.disk")
  const before = sha(readFileSync(disk))
  verify(run(["lsp"], input), "native")
  verify(run(["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--", "lsp"], input), "WATTLE")
  assert.equal(sha(readFileSync(disk)), before)
  console.log("Both editors locate symbols, hover and diagnostics across CR, LF and split CRLF.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
