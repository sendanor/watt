// WATT=... node scripts/check-cr-coverage.mjs shell.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 4)
const dir = mkdtempSync(join(tmpdir(), "watt-cr-coverage-"))
const read = file => readFileSync(join(dir, file))
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR

function run(args, status, input) {
  const r = spawnSync(cli, args, { cwd: dir, env, input, timeout: 90000, encoding: "utf8" })
  if (r.error) throw r.error
  assert.equal(r.status, status, args.join(" ") + "\n" + r.stdout + r.stderr)
  return r.stdout
}

// Keep the line count identical between C0 and the typed path. Only the
// optional second test reaches the instruction in the else branch.
function fixture(name, newline, header = newline, both = false, typed = false) {
  const lines = [
    "(module",
    typed ? "  (distinct $Flag i32)" : "  ;; Scalar control",
    '  (func $pick (export "pick") (param $v i32) (result i32)',
    "    (test $yes (args 1) (expect 7))",
    "    (if (result i32) (local.get $v)",
    "      (then",
    "        (i32.const 7))",
    "      (else",
    "        (i32.const 8)))))",
    "",
  ]
  if (both) lines.splice(4, 0, "    (test $no (args 0) (expect 8))")
  writeFileSync(join(dir, name), ";; @coverage lines >= 100%" + header + lines.join(newline))
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  fixture("lf.wat", "\n")
  fixture("pair.wat", "\r\n")
  fixture("mixed.wat", "\r", "\n")
  fixture("cr.wat", "\r")
  fixture("typed.watt", "\r", "\n", false, true)
  fixture("both.wat", "\r", "\r", true)
  // No --coverage flag. The directive itself must trigger and enforce measurement.
  for (const file of ["lf.wat", "pair.wat", "mixed.wat", "cr.wat", "typed.watt", "both.wat"]) {
    const complete = file === "both.wat"
    run(["test", file, "--report", file + ".json"], complete ? 0 : 1)
    const report = JSON.parse(read(file + ".json"))
    assert.equal(report.run.passed, complete, file)
    assert.deepEqual(report.run.coverage, {
      minimum: 100, passed: complete, total: 3, covered: complete ? 3 : 2, missing: complete ? [] : [10],
    }, file)
    const test = "(test $yes (args 1) (expect 7))"
    const start = read(file).indexOf(test)
    assert.deepEqual(report.tests[0].span, { line: 5, column: 5, start, end: start + test.length }, file)
  }

  // Both forms lower to the same load. Its address expression returns from
  // the function before the instruction on line seven can execute.
  const moduleText = body => [
    "(module",
    "  ;; @coverage lines >= 100%",
    "  (memory 1 1)",
    "  (record $Cell (field $value i32))",
    '  (func (export "main") (result i32)',
    ...body,
    "",
  ].join("\r\n")
  const early = moduleText([
    "    (test (args) (expect 7))",
    "    (record.get $Cell $value",
    "      (return (i32.const 7)))))",
  ])
  writeFileSync(join(dir, "field.watt"), early)
  writeFileSync(join(dir, "load.watt"), early.replace("record.get $Cell $value", "i32.load"))
  writeFileSync(join(dir, "reached.watt"), moduleText([
    "    (test (args) (expect 0))",
    "    (with-object $p $Cell 0 4 (result i32)",
    "      (record.get $Cell $value",
    "        (object.at $p 0)))))",
  ]))
  const reports = ["load.watt", "field.watt"].map(file => {
    run(["test", file, "--report", file + ".json"], 1)
    const report = JSON.parse(read(file + ".json"))
    assert.deepEqual(report.run.failures, [])
    assert.deepEqual(report.run.coverage, {
      minimum: 100, passed: false, total: 2, covered: 1, missing: [7],
    }, file)
    return report
  })
  assert.equal(reports[0].implementation_sha256, reports[1].implementation_sha256)

  // Give the address, store and value separate lines. The early return
  // skips the store, even though its first operand has already run.
  for (const [file, body, missing] of [
    ["store.watt", [
      "      (record.set $Cell $value",
      "        (object.at $p 0)",
      "        (return (i32.const 7))) (i32.const 88)))",
    ], [8]],
    ["address.watt", [
      "      (record.get $Cell $value",
      "        (object.addr $p",
      "          (return (i32.const 7))))))",
    ], [8, 9]],
  ]) {
    writeFileSync(join(dir, file), moduleText([
      "    (test (args) (expect 7))",
      "    (with-object $p $Cell 0 4 (result i32)",
      ...body,
      ")",
    ]))
    run(["test", file, "--report", file + ".json"], 1)
    const report = JSON.parse(read(file + ".json"))
    assert.deepEqual(report.run.failures, [])
    assert.deepEqual(report.run.coverage.missing, missing, file)
  }

  run(["disk", "create", "qa.disk", ...modules, "both.wat", "typed.watt", "field.watt", "reached.watt"], 0)
  const before = read("qa.disk")
  // The ordinary shell stops at the first failure, so run the passing control first.
  const text = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], 1,
    "test both.wat\ntest typed.watt\nexit\n")
  assert.deepEqual(text.split(/\r?\n/).filter(line => line.includes(" coverage ")), [
    "PASS coverage 3/3 lines, missing []", "FAIL coverage 2/3 lines, missing [10]",
  ])
  assert.ok(before.equals(read("qa.disk")))
  const fields = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], 1,
    "test reached.watt\ntest field.watt\nexit\n")
  assert.deepEqual(fields.split(/\r?\n/).filter(line => line.includes(" coverage ")), [
    "PASS coverage 3/3 lines, missing []", "FAIL coverage 1/2 lines, missing [7]",
  ])
  assert.ok(before.equals(read("qa.disk")))
  console.log("CR, LF and CRLF preserve coverage minimums and uncovered instructions.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
