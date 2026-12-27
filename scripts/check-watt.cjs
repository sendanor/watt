// Exercise the public CLI on every tracked WATT program and WAT fixture.
const { execFileSync, spawn } = require("node:child_process")
const assert = require("node:assert/strict")
const { resolve } = require("node:path")
const { closeSync, createReadStream, mkdtempSync, openSync, rmSync, writeFileSync } = require("node:fs")

process.chdir(resolve(__dirname, ".."))
const watt = process.env.WATT || "target/debug/watt"
// WATT-048 Keep examples, bootstrap programs and their separate suites in the documentation checks.
const files = execFileSync("git", ["ls-files", "-z", "--", "*.watt", "*.wat"], {
  encoding: "utf8"
}).split("\0").filter(Boolean)

// Shared hosts default to one file. An explicit second slot never changes
// per-file commands, test coverage or the order of the final index.
const jobs = process.env.WATT_PROGRAM_JOBS ?? "1"
assert(jobs === "1" || jobs === "2", "WATT_PROGRAM_JOBS must be 1 or 2")
const maxOutput = 8 << 20
const active = new Set()
let stopped = false

function terminate(child) {
  // A wrapper may leave its stdout pipe open. Still wait for the child's close.
  child.stdout?.destroy()
  child.kill("SIGKILL")
}

function stop() {
  stopped = true
  for (const child of active) terminate(child)
}
for (const [signal, status] of [["SIGINT", 130], ["SIGTERM", 143], ["SIGHUP", 129]]) {
  process.on(signal, () => {
    process.exitCode ||= status
    stop()
  })
}

function invoke(stderr, args) {
  return new Promise((resolve, reject) => {
    if (stopped) return reject(new Error("Source check interrupted"))
    const child = spawn(watt, args, { stdio: ["ignore", "pipe", stderr] })
    active.add(child)
    let remaining = maxOutput
    let failure
    const chunks = []
    child.stdout?.on("data", chunk => {
      if (failure) return
      chunks.push(chunk.subarray(0, remaining))
      remaining -= chunk.length
      if (remaining < 0) {
        failure = new Error("stdout maxBuffer length exceeded")
        terminate(child)
      }
    })
    child.stdout?.on("error", error => {
      failure ??= error
      terminate(child)
    })
    child.on("error", error => { failure ??= error })
    child.on("close", (code, signal) => {
      active.delete(child)
      const stdout = Buffer.concat(chunks)
      if (!failure && code === 0) return resolve(stdout.toString("utf8"))
      const reason = failure?.message ?? signal ?? code
      const error = new Error(`Command failed (${reason}): ${watt} ${args.join(" ")}`)
      error.stdout = stdout
      reject(error)
    })
  })
}

const run = (...args) => invoke("inherit", args)

// Pair independent test specifications with their passing implementations.
// The clamp example needs both its inline and external cases for coverage.
const suites = new Map([
  ["examples/agent/checks.watt", "examples/agent/math.watt"],
  ["examples/contracts/clamp-tests.watt", "examples/contracts/clamp.watt"],
  ["examples/contracts/percentage-tests.watt", "examples/contracts/percentage.watt"],
  ["examples/proof/identity-spec.watt", "examples/proof/identity.wat"]
])
const paired = new Set(suites.values())
for (const [suite, target] of suites) {
  assert(files.includes(suite) && files.includes(target), `Missing ${suite} or ${target}`)
}
// Check the whole corpus with both formatters and both linters.
// Use a fresh module so a stale workspace cannot mask a change.
const tmp = mkdtempSync(resolve("target", "source-check-"))
process.on("exit", () => rmSync(tmp, { recursive: true, force: true }))
const sourceTool = resolve(tmp, "source.wasm")

async function checkFile(file, run, emit) {
  await run("fmt", file, "--check")
  await run("run", "--wasi", "--root", ".", sourceTool, "--", "fmt", file, "--check")
  await run("run", "--wasi", "--root", ".", sourceTool, "--", "lint", file, "--strict")
  if (file.startsWith("bootstrap/")) await run("lint", file, "--style", "--strict")
  await run("check", file)
  await run("lint", file, "--strict")
  for (const command of ["doc", "lint", "query"]) {
    const args = [command, file, "--format", "json"]
    const guest = await run("run", "--wasi", "--root", ".", sourceTool, "--", ...args)
    assert.deepEqual(JSON.parse(guest), JSON.parse(await run(...args)), file + " " + command)
  }
  for (const format of ["markdown", "tasks"]) {
    const args = ["doc", file, "--strict", "--format", format]
    assert.equal(await run("run", "--wasi", "--root", ".", sourceTool, "--", ...args), await run(...args), file)
  }
  const review = JSON.parse(await run("review", file))
  const guestReview = await run("run", "--wasi", "--root", ".", sourceTool, "--", "review", file)
  assert.deepEqual(JSON.parse(guestReview), review, file + " review")
  if (file === "examples/compat/bindings.watt") {
    emit("Native import supplied by scripts/compat.sh\n")
    return false
  }
  if (!suites.has(file) && (!review.tests.length || paired.has(file))) return false
  const args = suites.has(file) ? [suites.get(file), "--suite", file] : [file]
  const result = await run("test", ...args, "--coverage")
  emit(result)
  assert.match(result, /^PASS coverage \d+\/\d+ lines, missing \[\]$/m, file)
  return true
}

// Run one pair at a time. Only the later file needs a spool. Its sole visible
// stdout is either the binding note or the bounded coverage result.
const spool = resolve(tmp, "later.stderr")
async function checkGroup(group) {
  const fd = group.length === 2 ? openSync(spool, "w") : undefined
  try {
    console.log(group[0])
    const checks = group.map((file, i) => {
      let output = ""
      const execute = i === 0 ? run : (...args) => invoke(fd, args)
      // Observe a later rejection immediately, but report it in source order.
      return checkFile(file, execute, text => { output = text }).then(
        tested => ({ tested, output }), error => ({ error, output })
      )
    })
    let count = 0
    for (const [i, check] of checks.entries()) {
      if (i) console.log(group[i])
      const { tested, output, error } = await check
      if (i) {
        for await (const chunk of createReadStream(spool)) {
          await new Promise((resolve, reject) =>
            process.stderr.write(chunk, error => error ? reject(error) : resolve()))
        }
      }
      if (output) process.stdout.write(output)
      if (error) {
        stop()
        await Promise.all(checks)
        throw error
      }
      if (tested) count++
    }
    return count
  } finally {
    if (fd !== undefined) closeSync(fd)
  }
}

async function main() {
  await run("build", "bootstrap/source.watt", "-o", sourceTool)
  let tested = 0
  for (let i = 0; i < files.length; i += Number(jobs)) {
    tested += await checkGroup(files.slice(i, i + Number(jobs)))
  }
  const inputs = files.filter(file => file.startsWith("bootstrap/"))
  const parts = []
  for (const file of inputs) {
    parts.push(await run("run", "--wasi", "--root", ".", sourceTool, "--", "index-entry", file, "json", ""))
  }
  writeFileSync(resolve(tmp, "parts"), parts.join(""))
  const report = await run("run", "--wasi", "--root", tmp, sourceTool, "--", "index-join", "parts")
  assert.deepEqual(JSON.parse(report), JSON.parse(await run("index", ...inputs, "--json")), "bootstrap index")
  console.log(`PASS checked ${files.length} sources and ran ${tested} test suites`)
}

main().catch(error => {
  if (process.exitCode) return
  if (error.stdout) {
    process.stdout.write(error.stdout)
    console.error(error.message)
  } else {
    console.error(error)
  }
  // The runner historically exits 1 on a failed check. Retain the child's
  // actual exit status in the command diagnostic above.
  process.exitCode = 1
})
