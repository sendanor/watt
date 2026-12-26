// WATT=... node scripts/check-query-layout-boundary.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { createHash } from "node:crypto"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, modules.length + 2, "Supply the shell, source and compiler modules")

// The last aligned f64 ends at the largest multiple of eight representable
// as a memory32 size. Inspect the constants without allocating linear memory.
const size = 2 ** 32 - 8
const offset = size - 8
const source = `(module $Control
  (record $Table (size ${size})
    (field $last (readonly f64) offset=${offset}))
  ;; Return the byte offset as an i32 bit pattern.
  (func $Table (export "last_byte_offset") (result i32)
    (test $last_field (args) (expect -16))
    (offsetof $Table $last))
  (func (export "stride") (result i32) (sizeof $Table)))
`
const suite = `(interface $Controls
  (func $reserve (param $time i32) (param $cost i32) (result i32)))
(test-suite $Limits
  (target $Controls)
  (test $reserve $normal (args 20 9) (expect 11)))
`.replaceAll("\n", "\r\n")
const files = {
  "table.watt": source,
  "past.watt": source.replace(`offset=${offset}`, `offset=${size}`),
  "suite.watt": suite,
}
const cwd = mkdtempSync(join(tmpdir(), "watt-layout-limit-"))
function run(...args) {
  return execFileSync(cli, args, { cwd, env: defaultHostEnv, timeout: 120000 })
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  for (const [file, text] of Object.entries(files)) writeFileSync(join(cwd, file), text)
  run("disk", "create", "work.disk", ...modules, ...Object.keys(files))
  const before = readFileSync(join(cwd, "work.disk"))
  run("build", "table.watt", "-o", "table.wasm")
  const { instance } = await WebAssembly.instantiate(readFileSync(join(cwd, "table.wasm")))
  assert.equal(instance.exports.last_byte_offset() >>> 0, offset)
  assert.equal(instance.exports.stride() >>> 0, size)

  for (const prefix of [[], ["run", "--shell", "--disk", "work.disk", "watt.wasm", "--"]]) {
    const query = (...args) => JSON.parse(run(...prefix, "query", ...args))
    const { type, diagnostics } = query("table.watt", "--type", "Table")
    assert.deepEqual(diagnostics, [])
    assert.equal(type.name, "$Table")
    assert.equal(type.size, size)
    assert.equal(type.alignment, 8)
    assert.deepEqual(type.fields.map(f => [f.name, f.offset, f.size, f.readonly]), [["$last", offset, 8, true]])
    const past = query("past.watt", "--type", "$Table")
    assert.equal(past.type, null)
    assert.deepEqual(past.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    assert.equal(past.diagnostics[0].span.start, files["past.watt"].indexOf("offset="))

    const symbol = query("table.watt", "--symbol", "Table")
    assert.equal(Object.hasOwn(symbol, "type"), false)
    assert.deepEqual(symbol.symbols.map(f => [f.name, f.exports]), [["Table", ["last_byte_offset"]]])
    assert.deepEqual(symbol.symbols[0].fields.filter(f => f.kind === "test").map(f => f.value), ["-16"])
    // Keep the entire standalone interface snapshot, including its original CRLF span.
    assert.deepEqual(query("suite.watt"), {
      revision: createHash("sha256").update(suite).digest("hex"),
      file: "suite.watt", module: "$Controls", diagnostics: [], tasks: [],
      symbols: [{
        name: "reserve", exports: [], span: { line: 2, column: 3, start: 24, end: 88 },
        params: [["time", "i32"], ["cost", "i32"]], results: ["i32"], fields: [],
      }],
    })
  }
  assert.deepEqual(readFileSync(join(cwd, "work.disk")), before)
  console.log("Memory32 record queries and legacy query reports agree on both hosts.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
