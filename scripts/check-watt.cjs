// Exercise the public CLI on every tracked WATT program and WAT fixture.
const { execFileSync } = require("node:child_process")
const assert = require("node:assert/strict")
const { resolve } = require("node:path")
const { mkdtempSync, rmSync, writeFileSync } = require("node:fs")

process.chdir(resolve(__dirname, ".."))
const watt = process.env.WATT || "target/debug/watt"
// TODO WATT-048 Check the freeze checklist against the source markers, reviewed revisions and shipped examples.
const files = execFileSync("git", ["ls-files", "-z", "--", "*.watt", "*.wat"], {
  encoding: "utf8"
}).split("\0").filter(Boolean)

function run(...args) {
  return execFileSync(watt, args, { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"], maxBuffer: 8 << 20 })
}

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
let tested = 0
// Check the whole corpus with both formatters and both linters.
// Use a fresh module so a stale workspace cannot mask a change.
const tmp = mkdtempSync(resolve("target", "source-check-"))
process.on("exit", () => rmSync(tmp, { recursive: true, force: true }))
const sourceTool = resolve(tmp, "source.wasm")
run("build", "bootstrap/source.watt", "-o", sourceTool)
for (const file of files) {
  console.log(file)
  run("fmt", file, "--check")
  run("run", "--wasi", "--root", ".", sourceTool, "--", "fmt", file, "--check")
  run("run", "--wasi", "--root", ".", sourceTool, "--", "lint", file, "--strict")
  if (file.startsWith("bootstrap/")) run("lint", file, "--style", "--strict")
  run("check", file)
  run("lint", file, "--strict")
  for (const command of ["doc", "lint", "query"]) {
    const args = [command, file, "--format", "json"]
    const guest = run("run", "--wasi", "--root", ".", sourceTool, "--", ...args)
    assert.deepEqual(JSON.parse(guest), JSON.parse(run(...args)), file + " " + command)
  }
  for (const format of ["markdown", "tasks"]) {
    const args = ["doc", file, "--strict", "--format", format]
    assert.equal(run("run", "--wasi", "--root", ".", sourceTool, "--", ...args), run(...args), file)
  }
  const review = JSON.parse(run("review", file))
  const guestReview = run("run", "--wasi", "--root", ".", sourceTool, "--", "review", file)
  assert.deepEqual(JSON.parse(guestReview), review, file + " review")
  if (file === "examples/compat/bindings.watt") {
    console.log("Native import supplied by scripts/compat.sh")
    continue
  }
  if (!suites.has(file) && (!review.tests.length || paired.has(file))) continue
  const args = suites.has(file) ? [suites.get(file), "--suite", file] : [file]
  const result = run("test", ...args, "--coverage")
  process.stdout.write(result)
  assert.match(result, /^PASS coverage \d+\/\d+ lines, missing \[\]$/m, file)
  tested++
}
const inputs = files.filter(file => file.startsWith("bootstrap/"))
const parts = inputs.map(file =>
  run("run", "--wasi", "--root", ".", sourceTool, "--", "index-entry", file, "json", "")
)
writeFileSync(resolve(tmp, "parts"), parts.join(""))
const report = run("run", "--wasi", "--root", tmp, sourceTool, "--", "index-join", "parts")
assert.deepEqual(JSON.parse(report), JSON.parse(run("index", ...inputs, "--json")), "bootstrap index")
console.log(`PASS checked ${files.length} sources and ran ${tested} test suites`)
