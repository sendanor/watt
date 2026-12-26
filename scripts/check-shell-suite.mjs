// Run with the matching shell, source tool and compiler, in that order.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const work = mkdtempSync(join(tmpdir(), "watt-check-suite-"))
const read = name => readFileSync(join(work, name))
const write = (name, data) => writeFileSync(join(work, name), data)
const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm"]
const env = { ...defaultHostEnv }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR

function invoke(args, status, input) {
  const r = spawnSync(cli, args, { cwd: work, env, input, timeout: 60000 })
  if (r.error) throw r.error
  assert.equal(r.status, status, `${args.join(" ")}\n${r.stderr}`)
  if (status === 0) assert.equal(r.stderr.length, 0, r.stderr.toString())
  return r
}

function run(args, status = 0, input) {
  const r = invoke(args, status, input)
  assert.equal(r.stdout.length, 0)
  return r.stderr.toString()
}

try {
  const tools = ["watt.wasm", "source.wasm", "compiler.wasm"]
  tools.forEach((name, i) => write(name, readFileSync(process.argv[i + 2])))
  const suite = `(interface $Gauge (func $read (param i32) (result i32)))
(test-suite $Readings (target $Gauge)
  (test $read $sample (args 7) (expect 7)))
`
  write("case.watt", suite)
  write("bad.watt", suite.replace("expect 7", "expect 7.5"))
  write("entry.watt", '(module (func (export "read") (param i32) (result i32) local.get 0))')
  run(["build", "entry.watt", "-o", "out.wasm"])
  write("decl.watt", suite.replace("interface $Gauge", 'interface $"G\\61uge"'))
  write("use.watt", suite.replace("target $Gauge", 'target $"Gauge"'))
  write("wrong.watt", suite.replace("target $Gauge", 'target $"gauge"'))
  run(["disk", "create", "qa.disk", ...tools, "out.wasm", "decl.watt", "use.watt", "wrong.watt"])
  for (const file of ["case.watt", "bad.watt", "entry.watt"]) {
    run(["disk", "put", "qa.disk", "src/" + file, file])
  }
  run(["disk", "put", "qa.disk", "src-other/case.watt", "case.watt"])
  const before = read("qa.disk")
  // Compare each spelling to its own native digest. The identifier binding
  // is the same, but the implementation digest preserves the source tokens.
  const names = ["decl.watt", "use.watt"]
  const reports = names.map(name => JSON.parse(invoke(["review", name], 0).stdout))
  const commands = names.map(name => "review " + name + "\n").join("")
  const output = invoke(shell, 0, commands).stdout.toString().trim().split("\n")
  assert.deepEqual(output.map(line => JSON.parse(line)), reports)
  assert.ok(read("qa.disk").equals(before), "review changed the saved disk")
  assert.match(run(["review", "wrong.watt"], 2), /interface/)
  // The scratch output is also named out.wasm. A check must never publish it.
  run(shell, 0, "check src/entry.watt\ncheck src/case.watt\ncheck --root src src/case.watt\n")
  assert.ok(read("qa.disk").equals(before), "check changed the saved disk")
  for (const [command, diagnostic] of [
    ["review wrong.watt", /interface/],
    ["check src/bad.watt --root src", /bad\.watt/],
    ["check --root src src-other/case.watt", /outside.*root/],
    ["build src/case.watt -o out.wasm", /case\.watt/],
  ]) {
    const err = run([...shell, "--", ...command.split(" ")], 2)
    assert.match(err, diagnostic)
    assert.doesNotMatch(err, /wasm backtrace|command trapped/i)
    assert.ok(read("qa.disk").equals(before), command)
  }
  console.log("WATTLE checks suites without publishing them or accepting them as builds.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
