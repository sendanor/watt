// WATT=... node scripts/check-nested-macro-origins.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5)
const cwd = mkdtempSync(join(tmpdir(), "watt-nested-origins-"))

function run(args, input) {
  const r = spawnSync(cli, args, { cwd, env: defaultHostEnv, input, encoding: "utf8", timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, 0, args.join(" ") + "\n" + r.stderr)
  return r.stdout
}

function span(rows, row, token) {
  const col = rows[row].indexOf(token)
  assert.notEqual(col, -1)
  const before = rows[row].slice(0, col)
  const start = Buffer.byteLength([...rows.slice(0, row), before].join("\r\n"))
  return { start, end: start + Buffer.byteLength(token), line: row + 1, column: [...before].length + 1 }
}

function fixture(order, broken) {
  const inner = "(macro $inner (result i32) (" + (broken ? "call $missing" : "i32.const 7") + "))"
  const first = order === "backward" ? '$"inn\\65r"' : "$inner"
  const outer = '  (macro $outer (result i32) (; 🌍 ;) (i32.add (' + first + ') ($inner)))'
  const main = '  (func (export "probe") (result i32) '
  const rows = ["(module ;; ä", "  " + inner]
  if (order === "forward") rows.splice(1, 0, outer)
  else if (order !== "unused") rows.push(outer)
  rows.push(main + ({ direct: "(i32.add ($outer) ($inner))", unused: "(i32.const 3)" }[order] || "($outer)") + "))")
  const definition = span(rows, rows.indexOf("  " + inner), inner)
  // Prefer a call in a function, then the earliest macro call, then the definition.
  let site = definition
  if (order === "direct") site = span(rows, rows.length - 1, "$inner")
  else if (order !== "unused") site = span(rows, rows.indexOf(outer), first)
  const file = order + (broken ? "-bad" : "") + ".watt"
  writeFileSync(join(cwd, file), rows.join("\r\n"))
  return { file, definition, site, args: broken ? ["query", file] : ["expand", file, "--json"] }
}

function verify({ file, definition, site }, report) {
  if (report.origins) {
    // An appended helper replaces zero bytes. Exclude the blanked declaration.
    const helpers = report.origins.filter(o => o.definition.start === definition.start &&
      o.replaced.start === o.replaced.end)
    assert.equal(helpers.length, 1, file)
    assert.deepEqual(helpers[0].definition, definition, file)
    assert.deepEqual(helpers[0].site, site, file)
  } else {
    const errors = report.diagnostics.filter(d => d.code === "INVALID_SOURCE")
    assert.equal(errors.length, 1, file)
    assert.deepEqual(errors[0].related, [file, definition], file)
    assert.deepEqual(errors[0].span, { ...site, end: site.start + 1 }, file)
  }
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(cwd, name)))
  const cases = ["forward", "backward", "direct", "unused"].flatMap(order =>
    [fixture(order, false), fixture(order, true)])
  for (const c of cases) verify(c, JSON.parse(run(c.args)))
  run(["disk", "create", "qa.disk", ...modules, ...cases.map(c => c.file)])
  const before = readFileSync(join(cwd, "qa.disk"))
  const input = [...cases.map(c => c.args.join(" ")), "exit", ""].join("\n")
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"], input)
  const reports = output.trimEnd().split("\n").map(line => JSON.parse(line))
  assert.equal(reports.length, cases.length)
  cases.forEach((c, i) => verify(c, reports[i]))
  assert.deepEqual(readFileSync(join(cwd, "qa.disk")), before)
  console.log("Nested helper calls, direct calls and unused definitions retain original source locations.")
} finally {
  rmSync(cwd, { recursive: true, force: true })
}
