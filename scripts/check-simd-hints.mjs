// Exercise opt-in hints through the actual WASI source tool entry point.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { closeSync, openSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"

const sourceTool = readFileSync(new URL("../bootstrap/source.watt", import.meta.url), "utf8")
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
  writeFileSync(wat, sourceTool)
  execFileSync(process.env.WAT2WASM || "wat2wasm", [wat, "-o", wasm], { stdio: "inherit" })
  const tool = new WebAssembly.Module(readFileSync(wasm))
  const run = (source, args, limit = 100) => {
    const file = join(work, "fixture.watt")
    writeFileSync(file, source)
    const out = join(work, "stdout")
    const err = join(work, "stderr")
    const stdout = openSync(out, "w")
    const stderr = openSync(err, "w")
    let status
    try {
      const wasi = new WASI({
        version: "preview1", args: ["source", ...args], preopens: { "/home": work },
        stdout, stderr, returnOnExit: true,
      })
      const instance = new WebAssembly.Instance(tool, wasi.getImportObject())
      instance.exports.watt_lint_diagnostics.value = limit
      status = wasi.start(instance)
    } finally {
      closeSync(stderr)
      closeSync(stdout)
    }
    assert.equal(readFileSync(file, "utf8"), source)
    return { status, out: readFileSync(out, "utf8"), err: readFileSync(err, "utf8") }
  }
  const lint = (source, ...options) => run(source, ["lint", "fixture.watt", ...options])
  const report = (source, options, status = 0) => {
    const result = lint(source, "--json", ...options)
    assert.equal(result.status, status, result.err)
    assert.equal(result.err, "")
    return JSON.parse(result.out)
  }

  const lane = (n, op = "i32.add", left = `$input${n}`, target = `$out${n}`) =>
    `(local.set ${target} (${op} (local.get ${left}) (local.get $base)))`
  const lanes = [0, 1, 2, 3].map(n => lane(n))
  const sources = "(param $base i32) " + [0, 1, 2, 3].map(n => `(param $input${n} i32)`).join(" ")
  const results = [0, 1, 2, 3].map(n => `(local $out${n} i32)`).join(" ")
  const fixture = ({ params = sources, locals = results, body = lanes, lead = "" } = {}) =>
    `(module ${lead}\n  ;; ≥ Four lanes\n  (func $quad ${params} (result i32 i32 i32 i32)\n    ${locals}\n    ${body.join("\n    ")}\n    local.get $out0 local.get $out1 local.get $out2 local.get $out3))`

  const code = "SIMD_I32_QUAD"
  const message = "Four independent i32.add operations use distinct destinations. Consider i32x4.add if packing costs permit."
  const spans = source => {
    const bytes = Buffer.from(source)
    const startToken = "(local.set $out0"
    const lastLane = lane(3)
    const positions = []
    let end = 0
    for (let start = bytes.indexOf(startToken); start !== -1; start = bytes.indexOf(startToken, end)) {
      end = bytes.indexOf(lastLane, start) + lastLane.length
      const preceding = bytes.subarray(0, start).toString().split(/\n/)
      const column = Array.from(preceding.at(-1)).length + 1
      positions.push({ line: preceding.length, column, start, end })
    }
    return positions
  }

  const one = fixture()
  const two = one.slice(0, -1) + "\n" + one.slice(one.indexOf("  (func")).replace("$quad", "$second")
  for (const source of [one, two.replaceAll("\n", "\r\n")]) {
    const ordinary = report(source, ["--strict"])
    assert(!Object.hasOwn(ordinary, "hints"))
    const { hints, ...rest } = report(source, ["--simd-hints", "--strict"])
    assert.deepEqual(rest, ordinary)
    const record = run(source, ["simd-hints", "fixture.watt"])
    assert.equal(record.status, 0, record.err)
    assert.deepEqual(JSON.parse(record.out), hints)
    assert.deepEqual(hints, spans(source).map(span => ({
      code, op: "i32.add", lanes: 4, message, span, file: "fixture.watt",
    })))
    assert.equal(lint(source, "--strict").out, "")
    assert.deepEqual(lint(source, "--simd-hints", "--strict"), {
      status: 0, err: "",
      out: spans(source).map(({ line, column }) => `fixture.watt:${line}:${column} ${code} ${message}\n`).join(""),
    })
  }

  const warning = one.replace("local.get $out3))", "local.get $out3 i32.const 0 i32.add))")
  const ordinaryWarning = report(warning, ["--strict"], 1)
  const { hints: warningHints, ...rest } = report(warning, ["--simd-hints", "--strict"], 1)
  assert.deepEqual(rest, ordinaryWarning)
  assert.equal(warningHints.length, 1)
  assert(ordinaryWarning.diagnostics.some(d => d.code === "REDUNDANT_ADD_ZERO"))
  const textWarning = lint(warning, "--simd-hints", "--strict")
  assert.equal(textWarning.status, 1)
  const warningOffset = textWarning.out.indexOf("REDUNDANT_ADD_ZERO")
  assert(warningOffset >= 0 && warningOffset < textWarning.out.indexOf(code))
  const repeatedWarning = warning.replace("i32.const 0 i32.add))", "i32.const 0 i32.add i32.const 0 i32.add))")
  const limited = run(repeatedWarning, ["lint", "fixture.watt", "--simd-hints", "--strict", "--json"], 1)
  assert.equal(limited.status, 1, limited.err)
  const limitedReport = JSON.parse(limited.out)
  assert.equal(limitedReport.omitted, 1)
  assert.equal(limitedReport.diagnostics.length, 1)
  assert.deepEqual(limitedReport.hints, warningHints)

  const rejected = run(one, ["checked-query", "fixture.watt", "type mismatch", "lint", "--json", "--simd-hints"])
  assert.equal(rejected.status, 1, rejected.err)
  const rejectedReport = JSON.parse(rejected.out)
  assert.deepEqual(rejectedReport.hints, [])
  assert(rejectedReport.diagnostics.some(d => d.code === "INVALID_SOURCE"))

  for (const options of [
    ["--style"], ["--external", "missing.wat"], ["--simd-hints"], ["--source-only"], ["--format", "markdown"],
  ]) {
    const result = lint(one, "--simd-hints", ...options)
    assert.equal(result.status, 2, options.join(" "))
    assert.equal(result.out, "")
    assert.match(result.err, /Invalid source tool arguments/)
  }
  const malformed = lint(one.slice(0, -1), "--simd-hints", "--json")
  assert.equal(malformed.status, 2)
  assert.equal(malformed.out, "")
  assert.match(malformed.err, /unclosed parenthesis/)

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
    assert.deepEqual(report(source, ["--simd-hints"]).hints, [], label)
  }

  console.log("SIMD hints preserve lint reports and status, locate independent lanes, and suppress unsupported or rejected groups.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
