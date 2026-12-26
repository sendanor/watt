// Run with Node.js 24 and the native CLI as the first argument.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.argv[2] || process.env.WATT || "target/debug/watt")
const textDocument = { uri: "untitled:hover.wat" }
const rows = [
  "(module" + " ".repeat(248),
  '  (func $"🌊" (result i32) i32.const 5)',
  "  (func $wind (result i32) i32.const 7)",
  '  (func $caller (export "probe") (result i32)',
  '    (; 🌎 ä ;) (drop (call (; name 😉 ;) $"🌊")) (drop (call 1))',
  "    ;; call $wind",
  "    (drop (call",
  '\t  $"wind"))   (call $wind))',
  ")",
]
const expected = new Map()
let input = ""
function send(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id })
  input += "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body
}

send("initialize", {}, 0)
send("initialized", {})
let id = 0
for (const [index, breaks] of [["\n"], ["\r\n"], ["\r"], ["\r\n", "\r", "\n"]].entries()) {
  const text = rows.map((row, i) => row + breaks[i % breaks.length]).join("")
  const doc = { ...textDocument, version: index + 1 }
  if (!index) send("textDocument/didOpen", { textDocument: { ...doc, text } })
  else send("textDocument/didChange", { textDocument: doc, contentChanges: [{ text }] })

  function hover(line, character, name) {
    const position = { line, character }
    expected.set(++id, { version: doc.version, position, name })
    send("textDocument/hover", { textDocument, position }, id)
  }
  // JS string indices count UTF-16 units, including both halves of a surrogate pair.
  for (const [line, word, name] of [[4, '$"🌊"', '"🌊"'], [4, "1", "wind"], [7, '$"wind"', "wind"], [7, "$wind", "wind"]]) {
    const start = rows[line].indexOf(word)
    assert.ok(start > 0)
    hover(line, start - 1, "caller")
    for (let i = 0; i < word.length; i++) hover(line, start + i, name)
    hover(line, start + word.length, "caller")
  }
  hover(5, rows[5].indexOf("$wind"), "caller")
  hover(6, rows[6].length, "caller")
  hover(7, rows[7].length, null)
  hover(8, 0, null)
  hover(rows.length, 0, null)
}
send("shutdown", {}, id + 1)
send("exit", {})
const run = spawnSync(cli, ["lsp"], { input, env: defaultHostEnv })
assert.ifError(run.error)
assert.equal(run.status, 0, run.stderr.toString())
let data = run.stdout
let revisions = 0
while (data.length) {
  const end = data.indexOf("\r\n\r\n")
  assert.ok(end > 0)
  const length = Number(/^Content-Length: (\d+)$/im.exec(data.subarray(0, end).toString())?.[1])
  assert.ok(length > 0 && end + 4 + length <= data.length)
  const message = JSON.parse(data.subarray(end + 4, end + 4 + length))
  data = data.subarray(end + 4 + length)
  assert.equal(message.error, undefined)
  if (message.method === "textDocument/publishDiagnostics") {
    assert.deepEqual(message.params.diagnostics, [])
    revisions++
  } else if (message.id > 0 && message.id <= id) {
    const check = expected.get(message.id)
    assert.ok(check)
    const actual = message.result === null ? null : message.result.contents.value.split(" ")[0]
    assert.equal(actual, check.name, JSON.stringify(check))
    expected.delete(message.id)
  }
}
assert.equal(revisions, 4)
assert.equal(expected.size, 0)
console.log("Native hover positions verified:", id)
