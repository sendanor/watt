// A failed profile must not publish a success stream or replace either file.
import assert from "node:assert/strict"
import { checkGrowth } from "../tests/profile-growth.mjs"
import { spawnSync } from "node:child_process"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"
// TODO WATT-099 Compare the same typed workload and prior artifacts on every supported profile path.
const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
assert.equal(process.argv.length, 3, "Supply the WATTLE shell module")
const host = { ...defaultHostEnv }
for (const name of Object.keys(host)) {
  if (name.startsWith("WATT_DISK_")) delete host[name]
}
const workspace = mkdtempSync(join(tmpdir(), "watt-profile-output-"))
const read = name => readFileSync(join(workspace, name))
const write = (name, data) => writeFileSync(join(workspace, name), data)
const disk = ["disk", "cat", "dev"]
const shell = ["run", "--shell", "--disk", "dev", "watt.wasm", "--"]
const profile = (pb, json, file = "input.wasm") => ["profile", file, "--no-sampling", "--json",
  "--pprof", pb, "--report", json]

function invoke(args, settings) {
  const env = { ...host, ...settings }
  const r = spawnSync(cli, args, { cwd: workspace, env, timeout: 60000 })
  if (r.error) throw r.error
  return r
}

function run(args, failure, settings) {
  const r = invoke(args, settings)
  assert.equal(r.status, failure ? 2 : 0, `${args.join(" ")}\n${r.stderr}`)
  if (failure) {
    assert.ok(r.stderr.toString().includes(failure), r.stderr.toString())
    assert.equal(r.stdout.length, 0, `premature output for ${failure}`)
    assert.doesNotMatch(r.stderr.toString(), /command trapped|wasm backtrace/i)
  }
  return r.stdout
}

function compare(pb, json, expected) {
  const args = profile(pb, json)
  const native = run(args)
  const guest = run([...shell, ...args])
  for (const [stdout, saved] of [[native, read(json)], [guest, run([...disk, json])]]) {
    assert.deepEqual(JSON.parse(stdout).results, [expected])
    assert.deepEqual(stdout, Buffer.concat([saved, Buffer.from("\n")]))
  }
  assert.ok(read(pb).length > 0)
  assert.deepEqual(run([...disk, pb]), read(pb))
}

function checkPasses() {
  // Calls in one pass share memory. A new pass must start again at page
  // one, then see the second growth fail, producing 42 followed by 40.
  write("grow.wat", readFileSync(new URL("../tests/profile-growth.wat.txt", import.meta.url)))
  run(["build", "grow.wat", "-o", "grow.wasm"])
  const original = read("grow.wasm")
  run(["disk", "put", "dev", "grow.wasm", "grow.wasm"])
  const args = ["profile", "grow.wasm", "--invoke", "grow", "--arg", "1", "--arg", "41",
    "--iterations", "2", "--json", "--report", "grow.json", "--pprof", "grow.pb"]
  for (const enabled of [false, true]) {
    const options = enabled ? args : [...args, "--no-sampling"]
    for (const prefix of [[], shell]) {
      const output = run([...prefix, ...options])
      const saved = file => prefix.length ? run([...disk, file]) : read(file)
      assert.deepEqual(output, Buffer.concat([saved("grow.json"), Buffer.from("\n")]))
      const report = JSON.parse(output)
      assert.equal(report.timing.sampled_ns !== null, enabled)
      checkGrowth(saved("grow.pb"), report, original, enabled)
    }
    if (!enabled) assert.deepEqual(read("grow.pb"), run([...disk, "grow.pb"]))
  }
  const prior = ["grow.pb", "grow.json", "dev"]
  const saved = prior.map(read)
  for (const setting of ["WATT_PROFILE_FUEL", "WATT_PROFILE_DRIVER_FUEL"]) {
    for (const prefix of [[], shell]) {
      run([...prefix, ...args], "fuel limit 1, set " + setting, { [setting]: "1" })
      assert.deepEqual(prior.map(read), saved)
    }
  }
  assert.deepEqual(read("grow.wasm"), original)
  assert.deepEqual(run([...disk, "grow.wasm"]), original)
}

try {
  write("watt.wasm", readFileSync(process.argv[2]))
  const source = readFileSync(join(import.meta.dirname, "../examples/hello.wat"), "utf8")
  write("input.wat", source)
  run(["build", "input.wat", "-o", "input.wasm"])
  run(["disk", "create", "--indexed", "dev", "watt.wasm", "input.wasm"])
  for (const name of ["out.pb", "out.json"]) {
    mkdirSync(join(workspace, name))
    run(["disk", "put", "dev", name + "/keep", "input.wat"])
  }

  compare("prior.pb", "prior.json", 42)
  const pb = read("prior.pb")
  const json = read("prior.json")
  const guestJson = run([...disk, "prior.json"])
  write("input.wat", source.replace("const 42", "const 43"))
  run(["build", "input.wat", "-o", "input.wasm"])
  run(["disk", "put", "dev", "input.wasm", "input.wasm"])
  const before = read("dev")
  for (const root of ["missing", "input.wasm", "missing/.."]) {
    run([...shell, ...profile("prior.pb", "prior.json"), "--root", root], "directory not found")
    assert.deepEqual(read("dev"), before)
  }
  // The directory must exist, but a saved module need not live inside it.
  const scoped = run([...shell, "profile", "input.wasm", "--no-sampling", "--json", "--root", "out.pb"])
  assert.deepEqual(JSON.parse(scoped).results, [43])
  assert.deepEqual(read("dev"), before)
  for (const blocked of ["out.json", "out.pb"]) {
    const args = blocked === "out.json" ? profile("prior.pb", blocked) : profile(blocked, "prior.json")
    run(args, blocked)
    assert.deepEqual(read("prior.pb"), pb)
    assert.deepEqual(read("prior.json"), json)
    run([...shell, ...args], blocked)
    assert.ok(read("dev").equals(before), `disk changed after rejecting ${blocked}`)
  }
  // Shell, input, two marker files and two prior outputs. Only one more file fits.
  const next = profile("next.pb", "next.json")
  run([...shell, ...next], "WATT_DISK_FILES", { WATT_DISK_FILES: "7" })
  assert.ok(read("dev").equals(before), "quota failure changed disk contents")
  compare("next.pb", "next.json", 43)
  assert.notDeepEqual(read("next.pb"), pb)
  assert.deepEqual(run([...disk, "prior.pb"]), pb)
  assert.deepEqual(run([...disk, "prior.json"]), guestJson)
  // The actual export must be invoked and recorded under its unescaped name.
  const name = "toimi\nPASS forged (1)\nend"
  write("label.wat", '(module (func (export "toimi\\0aPASS forged (1)\\0aend") (result i32) i32.const 37))')
  run(["build", "label.wat", "-o", "label.wasm"])
  run(["disk", "put", "dev", "label.wasm", "label.wasm"])
  for (const prefix of [[], shell]) {
    const text = run([...prefix, "profile", "label.wasm", "--invoke", name,
      "--no-sampling", "--report", "label.json"]).toString()
    const report = JSON.parse(prefix.length ? run([...disk, "label.json"]) : read("label.json"))
    assert.equal(report.export, name)
    assert.deepEqual(report.results, [37])
    assert.ok(text.startsWith("toimi\\nPASS forged (1)\\nend results=[37] "), text)
    assert.doesNotMatch(text, /\nPASS /)
  }
  // A non-callable export and a disallowed start function fail before
  // execution. Neither may publish partial counters or a shell backtrace.
  write("entries.wat", `(module
    (global (export "value") i32 (i32.const 5))
    (func (export "arg") (param i32) (result i32) local.get 0)
    (func (export "fail") (result i32) unreachable))`)
  write("startup.wat", '(module (func $init unreachable) (start $init) (func (export "main") (result i32) i32.const 5))')
  for (const base of ["entries", "startup"]) {
    run(["build", base + ".wat", "-o", base + ".wasm"])
    run(["disk", "put", "dev", base + ".wasm", base + ".wasm"])
  }
  const snapshot = read("dev")
  for (const [file, entry, reason] of [
    ["entries.wasm", "absent", "failed to find function export `absent`"],
    ["entries.wasm", "value", "failed to find function export `value`"],
    ["entries.wasm", "arg", "failed to convert function `arg` to given type"],
    ["startup.wasm", "main", "profile disallows start functions"],
  ]) {
    const args = [...profile("prior.pb", "prior.json", file), "--invoke", entry]
    for (const prefix of [[], shell]) run([...prefix, ...args], reason)
    assert.deepEqual(read("dev"), snapshot)
    assert.deepEqual(read("prior.pb"), pb)
    assert.deepEqual(read("prior.json"), json)
  }
  const trap = invoke([...shell, ...profile("prior.pb", "prior.json", "entries.wasm"), "--invoke", "fail"])
  assert.equal(trap.status, 2)
  assert.equal(trap.stdout.length, 0)
  assert.match(trap.stderr.toString(), /command trapped[\s\S]*unreachable/)
  assert.deepEqual(read("dev"), snapshot)
  checkPasses()
  console.log("Rejected profiles preserve both outputs and publish no success stream.")
} finally {
  rmSync(workspace, { recursive: true, force: true })
}
