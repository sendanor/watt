// Run the actual prompt selector offline. No provider or host secrets.
import assert from "node:assert/strict"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"

const source = new WebAssembly.Module(readFileSync(process.argv[2]))
const dir = mkdtempSync(join(tmpdir(), "watt-excerpt-"))
const question = "What?\rKeep λ\r\nBoth lines."
const page = 65536

function select(text, range, header, snippet) {
  writeFileSync(join(dir, "input"), text)
  const stdout = openSync(join(dir, "frame"), "w")
  const stderr = openSync(join(dir, "error"), "w")
  let status
  try {
    const wasi = new WASI({
      version: "preview1", args: ["source", "explain", "input", range, "question"],
      preopens: { "/home": dir }, stdout, stderr, returnOnExit: true,
    })
    status = wasi.start(new WebAssembly.Instance(source, wasi.getImportObject()))
  } finally {
    closeSync(stdout)
    closeSync(stderr)
  }
  const frame = readFileSync(join(dir, "frame"), "utf8")
  const error = readFileSync(join(dir, "error"), "utf8")
  if (!header) {
    assert.equal(status, 2)
    assert.equal(frame, "")
    assert.match(error, /Invalid source line range/)
    return
  }
  assert.equal(status, 0, error)
  assert.ok(frame.startsWith(header + "\n"))
  const first = Number(header.split("-")[0])
  assert.deepEqual(JSON.parse(frame.slice(frame.indexOf("{"))), { question, first, snippet })
}

try {
  writeFileSync(join(dir, "question"), question)
  select("before\nchosen\nafter", "2", "2-2", "chosen")
  select("before\r\nchosen\r\nafter", "2", "2-2", "chosen\r")
  select("before\nchosen\rafter", "2", "2-2", "chosen")
  select("before\rchosen", "2", "2-2", "chosen")
  select("before\rA\rB\r\nC\nafter", "2-4", "2-4", "A\rB\r\nC")
  select("A\rB\r\nC\n", "", "1-4", "A\rB\r\nC\n")
  // The byte following a CR may be in the next 64 KiB read window.
  const pad = "x".repeat(page - 1)
  for (const ending of ["\r", "\r\n"]) {
    select(pad + ending + "chosen\nafter", "2", "2-2", "chosen")
    select(pad + ending + "chosen\nafter", "4", null)
  }
  const window = "x".repeat(page - 8) + "\nchosen\r"
  select(window + "after", "2", "2-2", "chosen")
  select(window + "\nafter", "2", "2-2", "chosen\r")
  select(window, "2", "2-2", "chosen")
  console.log("The offline explanation selector respects CR, LF and CRLF across read windows.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
