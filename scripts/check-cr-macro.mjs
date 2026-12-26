// WATT=... node scripts/check-cr-macro.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5)
const dir = mkdtempSync(join(tmpdir(), "watt-cr-macro-"))

function run(args, input, status = 0) {
  const r = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, encoding: "utf8", timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, args.join(" ") + "\n" + r.stderr)
  return status ? r.stderr : r.stdout
}

function source(ending, call) {
  return [
    "(module ;; λ 🌍",
    "  (macro $seven (result i32)",
    "    (i32.const 7))",
    "  (func (result i32) (" + call + ")))",
    "",
  ].join(ending)
}

try {
  // The byte span and the human-readable diagnostic refer to the same source.
  const broken = source("\r", "call $gone")
  const file = "broken.watt"
  writeFileSync(join(dir, file), broken)
  const start = Buffer.from(broken).indexOf("$gone")
  const { diagnostics: [problem] } = JSON.parse(run(["query", file]))
  assert.equal(problem.code, "INVALID_SOURCE")
  assert.deepEqual(problem.span, { line: 4, column: 28, start, end: start + 1 })
  for (const message of [problem.message, run(["check", file], undefined, 2)]) {
    assert.match(message, /unknown func/)
    assert.match(message, /:4:28\b/)
    assert.match(message, /4 \| .*call \$gone/)
  }

  // Blanking a multiline definition must not move any following declaration.
  const files = []
  const commands = []
  const native = []
  for (const [name, ending] of Object.entries({ lf: "\n", crlf: "\r\n", cr: "\r" })) {
    const path = name + ".watt"
    files.push(path)
    writeFileSync(join(dir, path), source(ending, "$seven"))
    const args = ["expand", path, "--json"]
    commands.push(args.join(" "))
    const report = JSON.parse(run(args))
    assert.match(report.text.split(/\r\n|[\r\n]/)[3], /^  \(func .*call /, path)
    assert.equal(report.origins[1].site.line, 4)
    assert.equal(report.origins[1].definition.line, 2)
    native.push(report)
  }

  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  run(["disk", "create", "qa.disk", ...modules, ...files])
  const disk = join(dir, "qa.disk")
  const before = readFileSync(disk)
  const output = run(["run", "--shell", "--disk", "qa.disk", "watt.wasm"],
    [...commands, "exit", ""].join("\n"))
  assert.deepEqual(output.trimEnd().split("\n").map(line => JSON.parse(line)), native)
  assert.deepEqual(readFileSync(disk), before)
  console.log("Macro erasure preserves following lines and C0 diagnostic locations.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
