// Run the internal source hint detector through the production guest parser.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

const sourceTool = readFileSync(new URL("../bootstrap/source.watt", import.meta.url), "utf8")
const marker = '  (memory (export "memory") 256)\n'
assert.equal(sourceTool.split(marker).length, 2)
const harness = `  (func (export "fixture_input") (result i32) global.get $input)
  (func (export "fixture_hint") (param $size i32) (result i32) (local $site i32)
    (global.set $end (i32.add (global.get $input) (local.get $size)))
    (call $utf8 (global.get $input) (global.get $end))
    (call $scan)
    (call $find_aliases)
    (local.set $site (call $simd_i32_quad (call $child (global.get $output) (i32.const 4200))))
    (if (i32.eqz (local.get $site)) (then (return (i32.const -1))))
    (i32.sub (i32.load (local.get $site)) (global.get $input)))
`
const work = mkdtempSync(join(tmpdir(), "watt-simd-hints-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

try {
  const wat = join(work, "source.wat")
  const wasm = join(work, "source.wasm")
  writeFileSync(wat, sourceTool.replace(marker, marker + harness))
  execFileSync(process.env.WAT2WASM || "wat2wasm", [wat, "-o", wasm], { stdio: "inherit" })
  const tool = new WebAssembly.Module(readFileSync(wasm))
  const unexpected = name => () => assert.fail(`unexpected guest I/O: ${name}`)
  const wasi = Object.fromEntries(WebAssembly.Module.imports(tool)
    .map(({ name }) => [name, unexpected(name)]))
  const hint = source => {
    const { exports } = new WebAssembly.Instance(tool, { wasi_snapshot_preview1: wasi })
    const bytes = Buffer.from(source)
    new Uint8Array(exports.memory.buffer).set(bytes, exports.fixture_input())
    return exports.fixture_hint(bytes.length)
  }

  const lane = (n, op = "i32.add", left = `$input${n}`, target = `$out${n}`) =>
    `(local.set ${target} (${op} (local.get ${left}) (local.get $base)))`
  const lanes = [0, 1, 2, 3].map(n => lane(n))
  const sources = "(param $base i32) " + [0, 1, 2, 3].map(n => `(param $input${n} i32)`).join(" ")
  const results = [0, 1, 2, 3].map(n => `(local $out${n} i32)`).join(" ")
  const fixture = ({ params = sources, locals = results, body = lanes, lead = "" } = {}) =>
    `(module ${lead}\n  ;; ≥ Four lanes\n  (func $quad ${params} (result i32 i32 i32 i32)\n    ${locals}\n    ${body.join("\n    ")}\n    local.get $out0 local.get $out1 local.get $out2 local.get $out3))`

  for (const source of [fixture(), fixture().replaceAll("\n", "\r\n")]) {
    assert.equal(hint(source), Buffer.from(source).indexOf("(local.set $out0"))
  }

  for (const [label, source] of [
    ["no function", "(module)"],
    ["type use", fixture({ lead: "(type $t (func))", params: "(type $t) " + sources })],
    ["three lanes", fixture({ body: lanes.slice(1) })],
    ["mixed operator", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.sub")] })],
    ["duplicate destination", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$input3", "$out0")] })],
    ["reads a prior result", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$out0")] })],
    ["unknown name", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$missing")] })],
    ["numbered alias", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "4")] })],
    ["quoted declaration", fixture({ params: sources.replace("$input1", '$"input1"') })],
    ["ambiguous binding", fixture({ params: sources + " (param $out1 i32)" })],
    ["different source type", fixture({ params: sources.replace("$input1 i32", "$input1 i64") })],
    ["different destination type", fixture({ locals: results.replace("$out1 i32", "$out1 i64") })],
    ["unnamed alias type", fixture({ lead: "(distinct $input1 i32)" })],
    ["intervening effect", fixture({ body: [lanes[0], "(call $record)", ...lanes.slice(1)] })],
    ["memory operand", fixture({ body: [lanes[0].replace("(local.get $input0)", "(i32.load (local.get $input0))"), ...lanes.slice(1)] })],
    ["control boundary", fixture({ body: [`(block ${lanes.join(" ")})`] })],
    ["flat prefix", fixture({ body: ["nop", ...lanes] })],
  ]) {
    assert.equal(hint(source), -1, label)
  }

  console.log("SIMD i32 source hint detects a four-lane group and rejects dependent or unsupported shapes.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
