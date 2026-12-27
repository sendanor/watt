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

function run(args, settings = {}, error, expected = error ? 2 : 0) {
  const result = spawnSync(watt, args, { cwd: work, env: { ...defaultHostEnv, ...settings }, timeout: 60000 })
  if (result.error) throw result.error
  const context = JSON.stringify(settings) + " " + args.join(" ") + "\n" + result.stderr
  assert.equal(result.status, expected, context)
  if (error) assert.match(result.stderr.toString(), error, context)
  if (result.stderr.includes("fuel limit ")) {
    assert.doesNotMatch(result.stderr.toString(), /wasm backtrace|<unknown>|command trapped/, context)
  }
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

// TODO WATT-015 Check every command and compiler budget at the host boundary, including nested private compilers.
function checkCommands() {
  const defaultCommand = /fuel limit 500000000, set WATT_COMMAND_FUEL/
  run(command, {}, defaultCommand)
  run(command, { WATT_COMPILER_FUEL: "1000000000" }, defaultCommand)
  run(command, { WATT_COMMAND_FUEL: "1000000000", WATT_COMPILER_FUEL: "1", WATT_COMPILER_TIMEOUT_MS: "1" })
  run(command, { WATT_COMMAND_TIMEOUT_MS: "1", WATT_COMMAND_FUEL: "1000000000" }, timeout)
  run([...command, "--", "WATT_COMMAND_FUEL=1000000000"], { WATT_COMMAND_FUEL: "1" }, fuel)
  // The start section runs during instantiation, before the WASI entry point.
  writeFileSync(join(work, "init.wat"), `(module (memory (export "memory") 1)
    (func $init (local $n i32)
      (local.set $n (i32.const 10000))
      (loop $again
        (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
    (start $init) (func (export "_start")))`)
  run(["build", "init.wat", "-o", "init.wasm"])
  const init = ["run", "--wasi", "init.wasm"]
  run(init, { WATT_COMMAND_FUEL: "2345" }, /fuel limit 2345, set WATT_COMMAND_FUEL/)
  run(init)
}

function checkCompilers() {
  const previous = readFileSync(join(work, "result.wasm"))
  // Make a successful replacement distinguishable from the previous module.
  writeFileSync(join(work, "entry.watt"), `(module (distinct $T i32)
    (func (export "probe") (result i32) (test (args) (expect 8)) i32.const 8))`)
  run(["disk", "put", "qa.disk", "entry.watt", "entry.watt"])
  const low = { WATT_COMPILER_FUEL: "1" }
  const override = { WATT_COMMAND_FUEL: "1", WATT_COMPILER_FUEL: "500000000" }
  // An inherited number still belongs to the compiler. Conversely, an
  // exhausted outer shell never reaches the more generous compiler grant.
  run(build, { WATT_COMMAND_FUEL: "2345" }, /fuel limit 2345, set WATT_COMPILER_FUEL/)
  assert.deepEqual(readFileSync(join(work, "result.wasm")), previous)
  run([...shell, ...guestBuild], override, /fuel limit 1, set WATT_COMMAND_FUEL/)
  assert.deepEqual(run(["disk", "cat", "qa.disk", "result.wasm"]), previous)
  run(build, override)
  const next = readFileSync(join(work, "result.wasm"))
  assert.notDeepEqual(next, previous)
  writeFileSync(join(work, "previous.wasm"), previous)
  const readDisk = () => run(["disk", "cat", "qa.disk", "result.wasm"])
  for (const flags of [[], ["--compiler", "other.wasm"]]) {
    const args = [...shell, ...flags, ...guestBuild]
    run(args, low, /fuel limit 1, set WATT_COMPILER_FUEL/)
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
  run(scalar, moreTest, /fuel limit 1000000, set WATT_RUN_FUEL/)
  run(suite, moreRun, fuel)
  assert.equal(run(scalar, moreRun).toString().trim(), "7")
  assert.equal(run(suite, moreTest).toString().match(/^PASS /gm)?.length, 2)
  run(suite, { WATT_TEST_FUEL: "0" }, /WATT_TEST_FUEL/)

  // The target may exhaust its own store before or after entering main.
  run(["build", "work.watt", "-o", "work.wasm"])
  writeFileSync(join(work, "start.wat"), `(module
    (func $init i32.const 5 drop i32.const 3 drop) (start $init)
    (func (export "main") (result i32) i32.const 7))`)
  run(["build", "start.wat", "-o", "start.wasm"])
  run(["disk", "create", "run.disk", "watt.wasm", "work.wasm", "start.wasm"])
  const before = readFileSync(join(work, "run.disk"))
  const runner = ["run", "--shell", "--disk", "run.disk", "watt.wasm", "--"]
  for (const prefix of [[], runner]) {
    for (const file of ["start.wasm", "work.wasm"]) {
      const command = [...prefix, "run", file]
      const rejected = run(command, { WATT_RUN_FUEL: "1" }, /fuel limit 1, set WATT_RUN_FUEL/)
      assert.equal(rejected.length, 0)
      assert.equal(run(command, moreRun).toString().trim(), "7")
    }
  }
  assert.deepEqual(readFileSync(join(work, "run.disk")), before)
}

function checkTestFuelDiagnostic() {
  writeFileSync(join(work, "test-budget.watt"), `(module
    (func (export "short") (result i32)
      (test $fast (args) (expect 7)) i32.const 7)
    (func (export "long") (result i32)
      (test $stop (args) (expect (trap unreachable)))
      (local $n i32)
      (local.set $n (i32.const 200))
      (loop $again
        (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
      unreachable))`)
  writeFileSync(join(work, "test-start.wat"), `(module
    (func $init (local $n i32)
      (local.set $n (i32.const 200))
      (loop $again
        (br_if $again (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
    (start $init)
    (func (export "short") (result i32) i32.const 7)
    (func (export "long") (result i32) unreachable))`)
  run(["build", "test-budget.watt", "-o", "test-budget.wasm"])
  run(["build", "test-start.wat", "-o", "test-start.wasm"])
  run(["test", "test-budget.watt", "--emit-wasm", "-o", "test-budget-suite.wasm"])
  for (const path of ["test-budget.wasm", "test-start.wasm", "test-budget-suite.wasm"]) {
    run(["disk", "put", "qa.disk", path, path])
  }
  const before = readFileSync(join(work, "qa.disk"))
  for (const prefix of [[], shell]) {
    const args = [...prefix, "test", "test-budget-suite.wasm", "--target", "test-budget.wasm"]
    const expected = "PASS test_short@fast (1)\nPASS test_long@stop (1)\n"
    assert.equal(run(args, { WATT_TEST_FUEL: "10000" }).toString(), expected)
    for (const limit of ["67", "83"]) {
      // The short test fits. The long test exhausts its store before its
      // expected trap. WATTLE must preserve the test grant, not the shell's.
      const error = new RegExp(
        `^error: test test_long@stop: all fuel consumed by WebAssembly \\(fuel limit ${limit}, set WATT_TEST_FUEL on the host\\)$`, "m"
      )
      assert.equal(run(args, { WATT_TEST_FUEL: limit }, error).length, 0)
    }
    assert.equal(run(args, { WATT_TEST_FUEL: "10000" }).toString(), expected)
    const startup = [...args.slice(0, -1), "test-start.wasm"]
    run(startup, { WATT_TEST_FUEL: "67" }, /^error: test test_short@fast: .*fuel limit 67, set WATT_TEST_FUEL/m)
    assert.equal(run(startup, { WATT_TEST_FUEL: "10000" }).toString(), expected)
  }
  assert.deepEqual(readFileSync(join(work, "qa.disk")), before)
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

// A benchmark root limits compiler inputs. A ready harness and target
// need only the shell, even when both binaries are outside that root.
function checkBinaryBenchmarkRoot() {
  run(["build", "square.watt", "-o", "square.wasm"])
  run(["bench", "square.watt", "--emit-wasm", "-o", "cases.wasm"])
  run(["disk", "create", "binary.disk", "watt.wasm", "square.wasm", "cases.wasm"])
  run(["disk", "put", "binary.disk", "src/square.watt", "square.watt"])
  run(["disk", "put", "binary.disk", "other/keep", "square.watt"])
  const before = readFileSync(join(work, "binary.disk"))
  const args = ["run", "--shell", "--disk", "binary.disk", "watt.wasm", "--",
    "bench", "cases.wasm", "--target", "square.wasm", "--iterations", "7", "--samples", "1", "--json"]
  const plain = JSON.parse(run(args))
  const scoped = JSON.parse(run([...args, "--root", "src"]))
  assert.equal(scoped.passed, true)
  assert.deepEqual(scoped.runtime.map(row => row.result), [1764, 1849])
  assert.equal(scoped.harness_sha256, plain.harness_sha256)
  assert.equal(scoped.target_sha256, plain.target_sha256)
  const missing = run([...args, "--root", "missing"], {}, /^error: directory not found$/m)
  assert.equal(missing.length, 0)
  const binaryShell = args.slice(0, args.indexOf("bench"))
  for (const [verb, label] of [["bench", "benchmark"], ["profile", "profile"]]) {
    const outside = run([...binaryShell, verb, "src/square.watt", "--root", "other"], {},
      new RegExp(`^error: source outside ${label} root$`, "m"))
    assert.equal(outside.length, 0)
  }
  assert.deepEqual(readFileSync(join(work, "binary.disk")), before)
}

function checkBenchmarkStartFuel() {
  // The target traps in the fixture only if its initializer ran to completion.
  writeFileSync(join(work, "trapping.wat"), `(module
    (func $init i32.const 5 drop i32.const 3 drop)
    (start $init)
    (func (export "square") (param i32) (result i32) unreachable))`)
  run(["build", "trapping.wat", "-o", "trapping.wasm"])
  run(["disk", "put", "binary.disk", "trapping.wasm", "trapping.wasm"])
  const before = readFileSync(join(work, "binary.disk"))
  const args = ["run", "--shell", "--disk", "binary.disk", "watt.wasm", "--",
    "bench", "cases.wasm", "--target", "trapping.wasm", "--json", "--report", "new.json"]
  const setup = run(args, { WATT_BENCH_SETUP_FUEL: "1" }, /fuel limit 1, set WATT_BENCH_SETUP_FUEL/)
  assert.equal(setup.length, 0)
  const trap = run(args, {}, /^(?!.*(?:fuel limit|FUEL)).*unreachable/s)
  assert.equal(trap.length, 0)
  assert.deepEqual(readFileSync(join(work, "binary.disk")), before)
}

function checkBenchSettings() {
  copyFileSync(join(root, "examples/measure/square.watt"), join(work, "square.watt"))
  checkBinaryBenchmarkRoot()
  checkBenchmarkStartFuel()
  run(["disk", "put", "qa.disk", "square.watt", "square.watt"])
  for (const prefix of [[], shell]) {
    const args = [...prefix, "bench", "square.watt", "--iterations", "7", "--samples", "3", "--json"]
    const settings = { WATT_BENCH_FUEL: "2100000", WATT_BENCH_SETUP_FUEL: "1200000" }
    const baseline = JSON.parse(run([...args, "--report", "baseline.json"], settings))
    assert.equal(baseline.environment.fuel_per_case, 2100000)
    assert.equal(baseline.environment.setup_fuel, 1200000)
    assert.equal(baseline.passed, true)
    const changed = JSON.parse(run([...args, "--baseline", "baseline.json"],
      { ...settings, WATT_BENCH_FUEL: "2200000" }))
    assert.equal(changed.comparisons[0].reason, "ENVIRONMENT_CHANGED_OR_UNKNOWN")
    const failed = run([...args, "--report", "baseline.json"], { WATT_BENCH_FUEL: "1" },
      /fuel limit 1, set WATT_BENCH_FUEL/)
    assert.equal(failed.length, 0)
    run(args, { WATT_BENCH_SETUP_FUEL: "0" }, /WATT_BENCH_SETUP_FUEL/)
    run(args, { WATT_BENCH_FUEL: "18446744073709551616" }, /WATT_BENCH_FUEL/)
    const recheck = [...prefix, "bench", "--recheck", "baseline.json", "--max-ns", "1000000000", "--json"]
    const saved = JSON.parse(run(recheck, { WATT_BENCH_FUEL: "1" }))
    assert.deepEqual(saved.runtime, baseline.runtime)
    if (prefix.length) {
      const exhausted = run(recheck, { WATT_BENCH_RECHECK_FUEL: "1" },
        /fuel limit 1, set WATT_BENCH_RECHECK_FUEL/)
      assert.equal(exhausted.length, 0)
    }
  }
  // The five initial files, square.watt and its report fill the grant.
  // Reject the write before printing either a text verdict or JSON.
  const image = () => readFileSync(join(work, "qa.disk"))
  // Keep the 64-bit checksums intact when replacing the three observations.
  const observations = run(["disk", "cat", "qa.disk", "baseline.json"]).toString()
    .replace(/"samples_ns_per_op":\s*\[[^\]]+\]/g, '"samples_ns_per_op":[20,20,20]')
  writeFileSync(join(work, "samples.json"), observations)
  run(["disk", "put", "qa.disk", "baseline.json", "samples.json"])
  const before = image()
  const recheck = [...shell, "bench", "--recheck", "baseline.json", "--max-ns", "21"]
  const quota = run([...recheck, "--report", "new.json"], { WATT_DISK_FILES: "7" },
    /^error: write "new\.json": .*WATT_DISK_FILES/m)
  assert.equal(quota.length, 0)
  assert.deepEqual(image(), before)

  for (const dir of ["blocked.json", "blocked.wasm"]) {
    run(["disk", "put", "qa.disk", dir + "/keep", "square.watt"])
  }
  const blocked = image()
  const live = run([...shell, "bench", "square.watt", "--iterations", "7", "--samples", "1",
    "--report", "blocked.json", "--json"], {}, /^error: write "blocked\.json": /m)
  assert.equal(live.length, 0)
  assert.deepEqual(image(), blocked)
  // The shell routes direct harness extraction through the compiler's WASI disk.
  const emit = run([...shell, "bench", "square.watt", "--emit-wasm", "-o", "blocked.wasm"],
    {}, /^compiler: WASI I\/O error$/m)
  assert.equal(emit.length, 0)
  assert.deepEqual(image(), blocked)
  // A scoped extraction returns its harness through the host measurement path.
  const scoped = run([...shell, "bench", "square.watt", "--root", ".", "--emit-wasm", "-o", "blocked.wasm"],
    {}, /^error: write "blocked\.wasm": invalid or conflicting disk path/m)
  assert.equal(scoped.length, 0)
  assert.deepEqual(image(), blocked)

  // The private compiler only sees sources. A report can fail on the
  // destination disk after the corresponding suite has already fit.
  const extract = [...shell, "--compiler", "compiler.wasm", "test", "--emit-wasm", "square.watt",
    "-o", "cases.wasm", "--report"]
  const conflict = run([...extract, "blocked.json"], {},
    /^error: write "blocked\.json": invalid or conflicting disk path/m)
  assert.equal(conflict.length, 0)
  assert.deepEqual(image(), blocked)
  const full = run([...extract, "cases.json"], { WATT_DISK_FILES: "10" },
    /^error: write "cases\.json": .*WATT_DISK_FILES/m)
  assert.equal(full.length, 0)
  assert.deepEqual(image(), blocked)
  assert.equal(run([...extract, "cases.json"]).length, 0)
  assert.equal(run(["disk", "cat", "qa.disk", "cases.wasm"]).readUInt32LE(0), 0x6d736100)
  assert.equal(JSON.parse(run(["disk", "cat", "qa.disk", "cases.json"])).tests.length, 1)

  const accepted = run([...recheck, "--report", "current.json", "--json"])
  assert.deepEqual(accepted, Buffer.concat([run(["disk", "cat", "qa.disk", "current.json"]), Buffer.from("\n")]))
  const saved = image()
  const failed = run([...shell, "bench", "--recheck", "baseline.json", "--max-ns", "20",
    "--report", "current.json"], {}, undefined, 1)
  assert.match(failed.toString(), /^FAIL max_ns=/m)
  assert.deepEqual(image(), saved)
}

function checkProfileSettings() {
  const args = ["profile", "entry.watt", "--invoke", "probe", "--json"]
  const settings = { WATT_PROFILE_TICKS: "1", WATT_PROFILE_PERIOD_US: "17",
    WATT_PROFILE_FUEL: "1234567", WATT_PROFILE_DRIVER_FUEL: "120000000" }
  for (const prefix of [[], shell]) {
    const command = [...prefix, ...args]
    const { cpu, results } = JSON.parse(run(command, settings))
    assert.deepEqual(results, [7])
    assert.equal(cpu.period_us, 17)
    assert.equal(cpu.tick_limit, 1)
    assert.equal(cpu.fuel_per_pass, 1234567)
    assert.ok(cpu.samples <= 1)
    assert.equal(cpu.sample_limit_reached, cpu.samples === 1)
    if (prefix.length) assert.equal(cpu.driver_fuel, 120000000)
    run(command, { WATT_PROFILE_FUEL: "1" }, /fuel limit 1, set WATT_PROFILE_FUEL/)
    run(command, { WATT_PROFILE_PERIOD_US: "0" }, /WATT_PROFILE_PERIOD_US/)
    run(command, { WATT_PROFILE_TICKS: "-1" }, /WATT_PROFILE_TICKS/)
  }
  const binary = ["profile", "result.wasm", "--invoke", "probe", "--json"]
  const baseline = readFileSync(join(work, "baseline.json"))
  const before = readFileSync(join(work, "qa.disk"))
  for (const prefix of [[], shell]) {
    const { cpu, results } = JSON.parse(run([...prefix, ...binary], settings))
    assert.deepEqual(results, [7])
    assert.equal(cpu.driver_fuel, 120000000)
    assert.equal(cpu.tick_limit, 1)
    const failed = run([...prefix, ...binary, "--report", "baseline.json"], { WATT_PROFILE_DRIVER_FUEL: "1" },
      /fuel limit 1, set WATT_PROFILE_DRIVER_FUEL/)
    assert.equal(failed.length, 0)
    assert.deepEqual(readFileSync(join(work, "qa.disk")), before)
    assert.deepEqual(readFileSync(join(work, "baseline.json")), baseline)
  }
  run([...shell, ...args], { WATT_PROFILE_DRIVER_FUEL: "1" }, /fuel limit 1, set WATT_PROFILE_DRIVER_FUEL/)
  run([...shell, ...args], { WATT_PROFILE_TICKS: "4097" }, /WATT_PROFILE_TICKS/)
  writeFileSync(join(work, "plain.wat"), '(module (func (export "probe") (result i32) i32.const 7))')
  args[1] = "plain.wat"
  assert.equal(JSON.parse(run(args, { WATT_PROFILE_TICKS: "4097" })).cpu.tick_limit, 4097)
}

try {
  prepare()
  checkBenchSettings()
  checkProfileSettings()
  checkStoreLimits()
  checkPureBudgets()
  checkTestFuelDiagnostic()
  checkCommands()
  checkCompilers()
  checkInvalidSettings()
  console.log("Verified host resource settings on the CLI and WATTLE.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
