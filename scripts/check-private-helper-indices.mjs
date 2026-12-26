// WATT=... node scripts/check-private-helper-indices.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5)
const cwd = mkdtempSync(join(tmpdir(), "watt-helper-indices-"))
function run(args, input, status = 0) {
  const r = spawnSync(cli, args, { cwd, env: defaultHostEnv, input, encoding: "utf8", timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, args.join(" ") + "\n" + r.stderr)
  if (status) assert.equal(r.stdout, "")
  return status ? r.stderr : r.stdout
}

// The import and probe occupy slots 0 and 1. Offset 2 is a table position.
// The generated helpers must never become addressable as functions 2 or 3.
const valid = [
  "(module ;; 𝄞",
  '  (import "ext" "value" (func $seed (result i32)))',
  "  (macro $plus (result i32) (i32.add (call 0) (i32.const 5)))",
  "  (macro $unused (result i32) (i32.const 13))",
  '  (func (export "probe") (result i32) ($plus))',
  '  (table (export "t") 4 funcref)',
  "  (elem (table 0) (i32.const 2) func 0 1))",
].join("\r\n")
// Index 2 is the final ordinary function. A private helper added by
// expansion occupies index 3, even though its macro is declared first.
const specialized = [
  "(module ;; Δ",
  "  (macro $private (result i32) (i32.const 42))",
  "  (generic $fn (param $T scalar) (func $fn (result i32) i32.const 5))",
  "  (specialize $first $fn i32)",
  '  (func (export "probe") (result i32) call 2)',
  "  (func $after (result i32) i32.const 11))",
].join("\r\n")
const invalid = [
  ["flat.watt", valid.replace("($plus)", "call 2"), "call 2"],
  ["nested.watt", valid.replace("call 0", "call 0x0_3"), "call 0x0_3"],
  ["elem.watt", valid.replace("func 0 1", "func 0 2"), "func 0 2"],
  ["start.watt", "(module (macro $init nop) (start 0))", "start 0"],
  ["capture.watt", specialized.replace("call 2", "call 3"), "call 3"],
]
const message = /function index cannot select a generated helper/i
function reject(snapshot, [file, text, match]) {
  const at = text.indexOf(match)
  assert.notEqual(at, -1, file)
  const prefix = text.slice(0, at + match.lastIndexOf(" ") + 1)
  const start = Buffer.byteLength(prefix)
  const lines = prefix.split("\r\n")
  const diagnostics = snapshot.diagnostics.filter(d => d.code === "INVALID_SOURCE")
  assert.equal(diagnostics.length, 1, file)
  assert.match(diagnostics[0].message, message)
  assert.deepEqual(diagnostics[0].span, {
    line: lines.length, column: [...lines.at(-1)].length + 1, start, end: start + 1,
  }, file)
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  writeFileSync(join(cwd, "valid.watt"), valid)
  run(["build", "valid.watt", "-o", "valid.wasm"])
  const original = readFileSync(join(cwd, "valid.wasm"))
  const instance = new WebAssembly.Instance(new WebAssembly.Module(original), { ext: { value: () => 8 } })
  const { probe, t } = instance.exports
  assert.equal(probe(), 13)
  assert.equal(t.get(2)(), 8)
  assert.equal(t.get(3), probe)
  const expanded = JSON.parse(run(["expand", "valid.watt", "--json"]))
  writeFileSync(join(cwd, "special.watt"), specialized)
  run(["build", "special.watt", "-o", "special.wasm"])
  const wasm = new WebAssembly.Module(readFileSync(join(cwd, "special.wasm")))
  assert.equal(new WebAssembly.Instance(wasm).exports.probe(), 11)
  for (const entry of invalid) {
    const [file, text] = entry
    writeFileSync(join(cwd, file), text)
    reject(JSON.parse(run(["query", file])), entry)
    assert.match(run(["build", file, "-o", "valid.wasm"], undefined, 2), message)
    assert.deepEqual(readFileSync(join(cwd, "valid.wasm")), original)
  }
  run(["disk", "create", "qa.disk", ...modules, "valid.watt", "special.watt", ...invalid.map(([file]) => file)])
  const disk = readFileSync(join(cwd, "qa.disk"))
  const commands = ["expand valid.watt --json", "expand special.watt --json",
    ...invalid.map(([file]) => "query " + file), "exit", ""]
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], commands.join("\n"))
  const [report, special, ...snapshots] = output.trimEnd().split("\n").map(line => JSON.parse(line))
  assert.deepEqual(report, expanded)
  assert.ok(special.text.includes('(func (export "probe") (result i32) call 2)'))
  assert.equal(snapshots.length, invalid.length)
  invalid.forEach((entry, i) => reject(snapshots[i], entry))
  assert.deepEqual(readFileSync(join(cwd, "qa.disk")), disk)
  console.log("Generated helpers stay outside the source function index space.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
