// With Node.js 24 and matching prebuilt tools, run:
// WATT=... node scripts/check-suite-query.mjs watt.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const tools = process.argv.slice(2).map(path => resolve(path))
assert.equal(tools.length, 3, "Supply the shell, source tool and compiler modules")
const suite = `(interface $Mission
  (func $award (param $rescued i32) (result i32)))
(test-suite $Awards
  (target $Mission)
  ;; First reward at the café.
  (test $award $earned (args 3) (expect 12))
  (test $award $empty (args 0) (expect 0)))
`.replaceAll("\n", "\r\n")
const wrong = suite.replace("(test $award", "(test $other")
const files = {
  "suite.watt": suite,
  "wrong.watt": wrong,
  "missing-argument.watt": suite.replace("(args 3)", "(args)"),
  "invalid-argument.watt": suite.replace("(args 3)", "(args 1.5)"),
  "invalid-expectation.watt": suite.replace("(expect 12)", "(expect 1.5)"),
  "invalid-trap.watt": suite.replace("(expect 12)", "(expect (trap missing-kind))"),
  "award.watt": `(module
  (func $award (export "award") (param $rescued i32) (result i32)
    (i32.mul (local.get $rescued) (i32.const 4))))\n`,
}
const work = mkdtempSync(join(tmpdir(), "watt-suite-query-"))
function run(...args) {
  const r = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, encoding: "utf8", timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, 0, `${args.join(" ")}\n${r.stderr}`)
  return r.stdout
}

try {
  const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
  modules.forEach((name, i) => writeFileSync(join(work, name), readFileSync(tools[i])))
  for (const [name, text] of Object.entries(files)) writeFileSync(join(work, name), text)
  run("disk", "create", "qa.disk", ...modules, ...Object.keys(files))
  const before = readFileSync(join(work, "qa.disk"))
  const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]
  const failures = []
  for (const [host, prefix] of [["native", []], ["WATTLE", guest]]) {
    // The test runner accepts the same standalone source as a numeric suite.
    const log = run(...prefix, "test", "suite.watt", "--impl", "award.watt")
    for (const name of ["earned", "empty"]) assert.ok(log.includes(`PASS test_award@${name} `), log)
    for (const file of ["suite.watt", "wrong.watt", "missing-argument.watt", "invalid-argument.watt", "invalid-expectation.watt", "invalid-trap.watt"]) {
      const report = JSON.parse(run(...prefix, "query", file, "--symbol", "award"))
      assert.equal(report.file, file)
      assert.deepEqual(report.symbols.map(s => s.name), ["award"])
      const errors = report.diagnostics.filter(d => d.code === "INVALID_SOURCE")
      const label = `${host} ${file}`
      if (file === "suite.watt") {
        if (errors.length) failures.push(`${label} rejected: ${errors[0].message}`)
        continue
      }
      // The error belongs to the first test or one of its tokens. It must
      // never point at the interface, the comment or the next test.
      const bytes = Buffer.from(files[file])
      const first = bytes.indexOf("(test $")
      const end = bytes.indexOf("\r\n", first)
      const [issue] = errors
      const span = issue?.span
      if (errors.length !== 1 || issue.file !== file || span?.line !== 6 ||
          !(first <= span.start && span.start < span.end && span.end <= end)) {
        failures.push(`${label} expected the bad test on line 6, got ${JSON.stringify(errors)}`)
      }
    }
  }
  assert.deepEqual(readFileSync(join(work, "qa.disk")), before)
  assert.deepEqual(failures, [])
  console.log("Standalone tests and query diagnostics agree on both hosts.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
