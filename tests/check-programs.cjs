// Exercise ordering, rejection and cancellation without compiling the corpus.
const { test } = require("node:test")
const assert = require("node:assert/strict")
const { spawnSync } = require("node:child_process")
const { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } = require("node:fs")
const { tmpdir } = require("node:os")
const { join } = require("node:path")

const sources = [
  "bootstrap/a.watt", "bootstrap/b.watt", "examples/compat/bindings.watt",
  "examples/agent/checks.watt", "examples/agent/math.watt",
  "examples/contracts/clamp-tests.watt", "examples/contracts/clamp.watt",
  "examples/contracts/percentage-tests.watt", "examples/contracts/percentage.watt",
  "examples/proof/identity-spec.watt", "examples/proof/identity.wat"
]

// The first pair can synchronize on a real process without race-prone timers.
const host = `#!/bin/sh
set -eu
role=native
case "$1" in
  build) printf 'fixture' > "$4"; exit 0 ;;
  run) test "$(cat "$5")" = fixture; PARTS="$4/parts"; shift 6; role=guest ;;
esac
printf '%s %s\\n' "$role" "$*" >> "$TRACE"
if test "$role" = native && test "$1" = fmt; then
    echo "checking $2" >&2
    case "$CASE/$2" in
        first/bootstrap/a.watt)
            while ! test -s "$PIDFILE"; do sleep 0.02; done ;;
        first/bootstrap/b.watt)
            trap '' TERM
            echo $$ > "$PIDFILE"
            exec sleep 15 ;;
        signal/bootstrap/a.watt)
            echo $$ > "$PIDFILE"
            kill -TERM "$PPID"
            exec sleep 15 ;;
        second/bootstrap/b.watt) ;;
        *) exit 0 ;;
    esac
    echo "FAIL $2"
    echo "details $2" >&2
    exit 7
fi
case "$1" in
    review) echo '{"tests":[]}' ;;
    test) echo 'PASS coverage 1/1 lines, missing []' ;;
    index-entry) echo "$2" ;;
    index-join) test "$(cat "$PARTS")" = "bootstrap/a.watt
bootstrap/b.watt"; echo '{}' ;;
    *) echo '{}' ;;
esac
`

test("the two-file check keeps serial output and cleans up after errors and signals", t => {
  const cwd = mkdtempSync(join(tmpdir(), "watt check "))
  t.after(() => rmSync(cwd, { force: true, recursive: true }))
  const file = s => join(cwd, s)
  mkdirSync(file("target"))
  mkdirSync(file("scripts"))
  writeFileSync(file("target/keep"), "unchanged")
  copyFileSync(join(__dirname, "../scripts/check-watt.cjs"), file("scripts/check-watt.cjs"))
  writeFileSync(file("git"), `#!/bin/sh
test "$*" = "ls-files -z -- *.watt *.wat" || exit 9
printf '%s\\0' ${sources.join(" ")}
`, { mode: 0o700 })
  writeFileSync(file("host"), host, { mode: 0o700 })
  function check(jobs, mode, code) {
    const trace = file("trace-" + jobs + mode)
    const pid = trace + ".pid"
    const env = { ...process.env, PATH: cwd + ":" + process.env.PATH, WATT: file("host"), CASE: mode, TRACE: trace, PIDFILE: pid }
    if (jobs) env.WATT_PROGRAM_JOBS = jobs
    else delete env.WATT_PROGRAM_JOBS
    const result = spawnSync(process.execPath, ["scripts/check-watt.cjs"], {
      cwd, env, encoding: "utf8", timeout: 10000
    })
    assert.ifError(result.error)
    assert.equal(result.status, code, result.stderr)
    assert.deepEqual(readdirSync(file("target")), ["keep"])
    assert.equal(readFileSync(file("target/keep"), "utf8"), "unchanged")
    if (mode === "first" || mode === "signal") {
      assert.throws(() => process.kill(Number(readFileSync(pid, "utf8")), 0), { code: "ESRCH" })
    }
    const calls = code === 0 ? readFileSync(trace, "utf8").trim().split("\n").sort() : []
    return { stdout: result.stdout, stderr: result.stderr, calls }
  }
  const serial = check("", "pass", 0)
  assert.match(serial.stdout, /PASS checked 11 sources and ran 4 test suites/)
  assert.deepEqual(check("2", "pass", 0), serial)
  const first = check("2", "first", 1)
  assert.match(first.stdout, /FAIL bootstrap\/a.watt/)
  assert.match(first.stderr, /Command failed \(7\)/)
  assert.match(first.stderr, /details bootstrap\/a.watt/)
  assert.doesNotMatch(first.stdout + first.stderr, /bootstrap\/b.watt/)
  assert.deepEqual(check("2", "second", 1), check("1", "second", 1))
  check("2", "signal", 143)
  assert.match(check("3", "invalid", 1).stderr, /WATT_PROGRAM_JOBS/)
})
