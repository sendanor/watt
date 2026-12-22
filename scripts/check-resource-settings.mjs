// Exercise host settings in fresh processes. No machine setting should
// change the default controls or leak from one invocation into the next.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const root = resolve(import.meta.dirname, "..")
const watt = resolve(process.env.WATT || join(root, "target/debug/watt"))
const work = mkdtempSync(join(tmpdir(), "watt-settings-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

function run(args, settings = {}, error) {
  const result = spawnSync(watt, args, { cwd: work, env: { ...defaultHostEnv, ...settings }, timeout: 60000 })
  if (result.error) throw result.error
  const context = JSON.stringify(settings) + " " + args.join(" ") + "\n" + result.stderr
  assert.equal(result.status, error ? 2 : 0, context)
  if (error) assert.match(result.stderr.toString(), error, context)
  return result.stdout
}

const build = ["build", "entry.watt", "-o", "result.wasm"]
const shell = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]
const guestBuild = ["build", "entry.watt", "result.wasm"]
const command = ["run", "--wasi", "count.wasm"]
const fuel = /fuel/i
const timeout = /interrupt|timed? ?out|deadline/i

function prepare() {
  // A finite command that needs more than the default 500 million units.
  writeFileSync(join(work, "count.wat"), `(module (memory (export "memory") 1)
    (func (export "_start") (local $n i32)
      (local.set $n (i32.const 120000000))
      (loop $again
        (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))`)
  run(["build", "count.wat", "-o", "count.wasm"])
  for (const [source, out] of [["compiler", "compiler"], ["shell", "watt"]]) {
    copyFileSync(join(root, "bootstrap", source + ".watt"), join(work, source + ".watt"))
    run(["build", source + ".watt", "-o", out + ".wasm"])
  }
  copyFileSync(join(work, "compiler.wasm"), join(work, "other.wasm"))
  writeFileSync(join(work, "entry.watt"), `(module (distinct $T i32)
    (func (export "probe") (result i32) (test (args) (expect 7)) i32.const 7))`)
  run(build)
  run(["disk", "create", "qa.disk", "watt.wasm", "compiler.wasm", "other.wasm", "entry.watt", "result.wasm"])
}

function checkCommands() {
  run(command, {}, fuel)
  run(command, { WATT_COMPILER_FUEL: "1000000000" }, fuel)
  run(command, { WATT_COMMAND_FUEL: "1000000000", WATT_COMPILER_FUEL: "1", WATT_COMPILER_TIMEOUT_MS: "1" })
  run(command, { WATT_COMMAND_TIMEOUT_MS: "1", WATT_COMMAND_FUEL: "1000000000" }, timeout)
  run([...command, "--", "WATT_COMMAND_FUEL=1000000000"], { WATT_COMMAND_FUEL: "1" }, fuel)
}

function checkCompilers() {
  const previous = readFileSync(join(work, "result.wasm"))
  // Make a successful replacement distinguishable from the previous module.
  writeFileSync(join(work, "entry.watt"), `(module (distinct $T i32)
    (func (export "probe") (result i32) (test (args) (expect 8)) i32.const 8))`)
  run(["disk", "put", "qa.disk", "entry.watt", "entry.watt"])
  const low = { WATT_COMPILER_FUEL: "1" }
  const override = { WATT_COMMAND_FUEL: "1", WATT_COMPILER_FUEL: "500000000" }
  run(build, override)
  const next = readFileSync(join(work, "result.wasm"))
  assert.notDeepEqual(next, previous)
  writeFileSync(join(work, "previous.wasm"), previous)
  const readDisk = () => run(["disk", "cat", "qa.disk", "result.wasm"])
  for (const flags of [[], ["--compiler", "other.wasm"]]) {
    const args = [...shell, ...flags, ...guestBuild]
    run(args, low, fuel)
    assert.deepEqual(readDisk(), previous)
    run(args, { WATT_COMPILER_FUEL: "500000000" })
    assert.deepEqual(readDisk(), next)
    run(["disk", "put", "qa.disk", "result.wasm", "previous.wasm"])
  }
  // Use enough instructions to exceed a 1 ms deadline even on a fast host.
  writeFileSync(join(work, "entry.watt"), "(module (distinct $T i32) (func " + "nop ".repeat(60000) + "))")
  run(build, { WATT_COMPILER_TIMEOUT_MS: "1" }, timeout)
  run(build, { WATT_COMMAND_TIMEOUT_MS: "1" }, timeout)
  assert.deepEqual(readFileSync(join(work, "result.wasm")), next)
  run(build, { WATT_COMMAND_TIMEOUT_MS: "1", WATT_COMPILER_TIMEOUT_MS: "30000" })
  assert(WebAssembly.validate(readFileSync(join(work, "result.wasm"))))
}

function checkStoreLimits() {
  // The host checks a non-exported memory at startup and on each grow.
  // C0 supports table minima but not the reference-types table.grow opcode.
  writeFileSync(join(work, "limits.wat"), `(module (table 3 funcref) (memory 2)
    (func (export "main") (result i32) (memory.grow (i32.const 1))))`)
  const args = ["run", "limits.wat"]
  run(args, { WATT_TABLE_ELEMENTS: "2" }, /table/i)
  run(args, { WATT_MEMORY_BYTES: "131071" }, /memory/i)
  for (const [bytes, result] of [["196607", "-1"], ["196608", "2"]]) {
    const out = run(args, { WATT_TABLE_ELEMENTS: "3", WATT_MEMORY_BYTES: bytes })
    assert.equal(out.toString().trim(), result)
  }
}

function checkPureBudgets() {
  // Each call costs more than one million units. Both tests must fit
  // independently even though their combined cost exceeds two million.
  writeFileSync(join(work, "work.watt"), `(module
    (func $work (param $n i32) (result i32)
      (loop $again
        (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
      i32.const 7)
    (func (export "main") (result i32)
      (test (args) (expect 7))
      (call $work (i32.const 240000)))
    (func (export "second") (result i32)
      (test (args) (expect 7))
      (call $work (i32.const 240000))))`)
  const scalar = ["run", "work.watt"]
  const suite = ["test", "work.watt"]
  const moreRun = { WATT_RUN_FUEL: "2000000" }
  const moreTest = { WATT_TEST_FUEL: "2000000" }
  run(scalar, moreTest, fuel)
  run(suite, moreRun, fuel)
  assert.equal(run(scalar, moreRun).toString().trim(), "7")
  assert.equal(run(suite, moreTest).toString().match(/^PASS /gm)?.length, 2)
  run(suite, { WATT_TEST_FUEL: "0" }, /WATT_TEST_FUEL/)
}

function checkInvalidSettings() {
  const before = readFileSync(join(work, "result.wasm"))
  writeFileSync(join(work, "entry.watt"), "(module (distinct $T i32))")
  for (const [key, value] of [
    ["WATT_COMMAND_TIMEOUT_MS", "1.5"],
    ["WATT_COMMAND_FUEL", "1 "],
    ["WATT_COMPILER_FUEL", "1e9"],
    ["WATT_COMPILER_TIMEOUT_MS", "0x20"],
  ]) {
    run(build, { [key]: value }, new RegExp(key))
  }
  assert.deepEqual(readFileSync(join(work, "result.wasm")), before)
}

try {
  prepare()
  checkStoreLimits()
  checkPureBudgets()
  checkCommands()
  checkCompilers()
  checkInvalidSettings()
  console.log("Verified host resource settings on the CLI and WATTLE.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
