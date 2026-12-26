// WATT=... node scripts/check-nul-comments.mjs source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const source = new WebAssembly.Module(readFileSync(process.argv[2]))
const compiler = new WebAssembly.Module(readFileSync(process.argv[3]))
const dir = mkdtempSync(join(tmpdir(), "watt-nul-comments-"))
const read = file => readFileSync(join(dir, file))

function native(args) {
  const r = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, timeout: 30000 })
  if (r.error) throw r.error
  return r
}

function guest(args) {
  const stdout = openSync(join(dir, "out"), "w")
  const stderr = openSync(join(dir, "err"), "w")
  try {
    const build = args[0] === "build"
    const wasi = new WASI({
      version: "preview1", args: [build ? "compiler" : "source", ...args],
      preopens: { "/home": dir }, returnOnExit: true, stdout, stderr,
    })
    const status = wasi.start(new WebAssembly.Instance(build ? compiler : source, wasi.getImportObject()))
    return { status, stdout: read("out"), stderr: read("err") }
  } finally {
    closeSync(stderr)
    closeSync(stdout)
  }
}

const doc = "begin\0end"
const fixture = comment => [
  "(module", "  " + comment,
  '  (func $probe (export "probe") (result i32) (i32.const 7)))', "",
].join("\r\n")
const valid = [fixture(";; " + doc), fixture("(; " + doc + " ;)")]
const invalid = ["(module (; nested (; ok ;) end\0", fixture(";; clean").replace('"probe"', '"pr\0be"')]

try {
  for (const run of [native, guest]) {
    for (const text of [...valid, ...invalid]) {
      const bad = invalid.includes(text)
      writeFileSync(join(dir, "case.wat"), text)
      const previous = Buffer.from("prior output")
      writeFileSync(join(dir, "out.wasm"), previous)
      for (const args of [["query", "case.wat"], ["fmt", "case.wat"], ["build", "case.wat", "-o", "out.wasm"]]) {
        const { status, stdout, stderr } = run(args)
        const label = run.name + " " + args[0] + " " + JSON.stringify(text)
        assert.equal(status, bad ? 2 : 0, label)
        if (bad) {
          assert.equal(stdout.length, 0, label)
          assert.ok(stderr.length, label)
          assert.deepEqual(read("out.wasm"), previous)
        } else if (args[0] === "query") {
          const report = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(stdout))
          assert.deepEqual(report.diagnostics, [])
          const field = report.symbols[0].fields.find(f => f.kind === "doc")
          assert.equal(field.value, doc)
          const { start, end } = field.span
          assert.deepEqual(read("case.wat").subarray(start, end), Buffer.from(doc))
        } else if (args[0] === "fmt") {
          assert.deepEqual(stdout, Buffer.from(text), label)
        } else {
          assert.equal(new WebAssembly.Instance(new WebAssembly.Module(read("out.wasm"))).exports.probe(), 7)
        }
      }
    }
  }
  console.log("Both toolchains preserve NUL in comments and reject truncated blocks and raw NUL in names.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
