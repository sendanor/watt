// Cheap, synthetic regression of the same-run reuse contract. No WATT build,
// real compiler, guest invocation, or persisted compatibility data is used.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { fileURLToPath } from "node:url"
import { test } from "node:test"
import { copyBootstrap, pinBootstrap, publishBootstrap, sealBootstrap, verifyAndRetainBootstrap } from "../scripts/compat-bootstrap.mjs"

const emptyWasm = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0])
const fixedWasm = Buffer.concat([emptyWasm, Buffer.from([0, 3, 1, 120, 0])])
const file = fileURLToPath(import.meta.url)

function prepare(root, work, watt) {
  mkdirSync(join(root, "bootstrap"))
  mkdirSync(join(root, "target"))
  mkdirSync(work)
  writeFileSync(join(work, ".watt-test-lock"), "")
  writeFileSync(join(work, ".watt-test-owner"), "watt-test-v1\n")
  writeFileSync(join(root, "bootstrap/compiler.watt"), "(module)\n")
  writeFileSync(join(root, "bootstrap/shell.watt"), "(module ;; C0 shell\n)\n")
  writeFileSync(join(work, "compiler.watt"), readFileSync(join(root, "bootstrap/compiler.watt")))
  writeFileSync(join(work, "c1.wasm"), emptyWasm)
  writeFileSync(join(work, "c2.wasm"), fixedWasm)
  writeFileSync(join(work, "c3.wasm"), fixedWasm)
  // Stub checks the exact C0 shell build command and writes a *different*
  // valid module than the fixed point, proving no C3-shell substitution.
  writeFileSync(watt, `#!/bin/sh\nset -eu\ntest "$#" = 4\ntest "$1" = build\ntest "$2" = shell.watt\ntest "$3" = -o\ntest "$4" = watt.wasm\nprintf '\\000asm\\001\\000\\000\\000' > "$4"\n`)
  chmodSync(watt, 0o700)
}

function inside(root, work, watt, scenario) {
  if (scenario === "override" || scenario === "cache") {
    assert.equal(pinBootstrap(root, watt, work), false)
    assert.equal(copyBootstrap(root, watt, work), false)
    return
  }
  if (scenario === "stale") {
    // Deliberately called without flock, even though its marker exists.
    assert.equal(pinBootstrap(root, watt, work), false)
    return
  }
  if (scenario === "imports") {
    writeFileSync(join(root, "bootstrap/compiler.watt"), '(module (import-source "x.watt"))\n')
    writeFileSync(join(work, "compiler.watt"), readFileSync(join(root, "bootstrap/compiler.watt")))
    assert.equal(pinBootstrap(root, watt, work), false)
    return
  }
  assert(pinBootstrap(root, watt, work))
  if (scenario === "host") {
    writeFileSync(watt, "changed host")
    assert.throws(() => sealBootstrap(root, watt, work), /fixture changed/)
    return
  }
  if (scenario === "source") {
    writeFileSync(join(root, "bootstrap/shell.watt"), "(module ;; changed\n)\n")
    assert.throws(() => sealBootstrap(root, watt, work), /fixture changed/)
    return
  }
  if (scenario === "mismatch") {
    writeFileSync(join(work, "c3.wasm"), emptyWasm)
    assert.throws(() => sealBootstrap(root, watt, work), /fixture changed/)
    return
  }
  sealBootstrap(root, watt, work)
  const shared = publishBootstrap(root, watt, work)
  assert.equal(shared, join(work, "verified-bootstrap"))
  process.env.WATT_COMPAT_BOOTSTRAP = shared
  const first = mkdtempSync(join(work, "capacity-"))
  const second = mkdtempSync(join(work, "resolution-"))
  assert(copyBootstrap(root, watt, first))
  assert.deepEqual(readFileSync(join(first, "compiler.wasm")), fixedWasm)
  assert.deepEqual(readFileSync(join(first, "watt.wasm")), emptyWasm)
  // A consumer's private output does not mutate the artifact supplied to the
  // next independently exercised disk.
  writeFileSync(join(first, "compiler.wasm"), emptyWasm)
  if (scenario === "late-grant") {
    process.env.WATT_COMPILER_FUEL = "7"
    assert.throws(() => copyBootstrap(root, watt, second), /default host grants/)
    return
  }
  if (scenario === "tampered") {
    writeFileSync(join(shared, "watt.wasm"), fixedWasm)
    assert.throws(() => copyBootstrap(root, watt, second), /fixture changed/)
    return
  }
  if (scenario === "late-fixedpoint") {
    writeFileSync(join(work, "c2.wasm"), emptyWasm)
    writeFileSync(join(work, "c3.wasm"), emptyWasm)
    assert.throws(() => copyBootstrap(root, watt, second), /fixture changed/)
    return
  }
  assert(copyBootstrap(root, watt, second))
  assert.deepEqual(readFileSync(join(second, "compiler.wasm")), fixedWasm)
  assert.deepEqual(readFileSync(join(second, "watt.wasm")), emptyWasm)
  if (scenario.startsWith("evidence-")) {
    const path = join(root, "timing.jsonl")
    const original = '{"phase":"probe","status":0}\n'
    writeFileSync(path, original, { mode: 0o600, flag: "wx" })
    process.env.WATT_COMPAT_TIMING_FILE = path
    if (scenario === "evidence-tampered") {
      writeFileSync(join(shared, "watt.wasm"), fixedWasm)
      assert.throws(() => verifyAndRetainBootstrap(root, watt, shared), /fixture changed/)
      assert.equal(readFileSync(path, "utf8"), original)
      return
    }
    if (scenario === "evidence-unsafe") {
      chmodSync(path, 0o644)
      assert.equal(verifyAndRetainBootstrap(root, watt, shared), false)
      chmodSync(path, 0o600)
      const link = join(root, "link.jsonl")
      symlinkSync(path, link)
      assert.equal(verifyAndRetainBootstrap(root, watt, shared, link), false)
      const missing = join(root, "missing.jsonl")
      assert.equal(verifyAndRetainBootstrap(root, watt, shared, missing), false)
      assert(!existsSync(missing))
      assert.equal(readFileSync(path, "utf8"), original)
      const inScratch = join(work, "in-scratch.jsonl")
      writeFileSync(inScratch, "", { mode: 0o600 })
      assert.equal(verifyAndRetainBootstrap(root, watt, shared, inScratch), false)
      assert.equal(readFileSync(inScratch, "utf8"), "")
      return
    }
    if (scenario === "evidence-disabled") {
      delete process.env.WATT_COMPAT_TIMING_FILE
      assert.equal(verifyAndRetainBootstrap(root, watt, shared), false)
      assert.equal(readFileSync(path, "utf8"), original)
      return
    }
    assert.equal(scenario, "evidence-persist")
    assert(verifyAndRetainBootstrap(root, watt, shared))
    const digest = bytes => createHash("sha256").update(bytes).digest("hex")
    const expected = { kind: "compat-bootstrap-verified", version: 1,
      c0: digest(readFileSync(watt)), compilerSource: digest(readFileSync(join(root, "bootstrap/compiler.watt"))),
      shellSource: digest(readFileSync(join(root, "bootstrap/shell.watt"))),
      c1: digest(emptyWasm), c2: digest(fixedWasm), c3: digest(fixedWasm),
      c0Shell: digest(emptyWasm), fixedPointEqual: true, settingsMatched: true }
    // The real compat EXIT trap removes the scratch containing the manifest.
    rmSync(work, { recursive: true, force: true })
    const rows = readFileSync(path, "utf8").trimEnd().split("\n").map(line => JSON.parse(line))
    assert.deepEqual(rows, [JSON.parse(original), expected])
    return
  }
  delete process.env.WATT_COMPAT_BOOTSTRAP
  assert.equal(copyBootstrap(root, watt, second), false)
}

if (process.argv[2] === "--inside") {
  inside(...process.argv.slice(3))
} else {
  for (const scenario of ["reuse", "host", "source", "mismatch", "tampered", "late-fixedpoint", "late-grant", "override", "cache", "stale", "imports", "evidence-persist", "evidence-tampered", "evidence-unsafe", "evidence-disabled"]) {
    test(`compatibility bootstrap ${scenario}`, t => {
      const root = mkdtempSync(join(tmpdir(), "watt-compat-fixture-"))
      t.after(() => rmSync(root, { recursive: true, force: true }))
      const work = join(root, "target/compat.Abc123XY")
      const watt = join(root, "watt")
      prepare(root, work, watt)
      const env = { ...process.env, TMPDIR: work, WATT_COMPAT_REUSE: "1" }
      delete env.WATT_COMPAT_BOOTSTRAP
      delete env.WATT_COMPAT_TIMING_FILE
      delete env.WATT_BUILD_CACHE_DIR
      delete env.WATT_TEST_CACHE_DIR
      delete env.WATT_COMPILER_FUEL
      if (scenario === "override") env.WATT_COMPILER_FUEL = "7"
      if (scenario === "cache") env.WATT_BUILD_CACHE_DIR = root
      const args = [process.execPath, file, "--inside", root, work, watt, scenario]
      const cmd = scenario === "stale" ? args : ["flock", "-n", join(work, ".watt-test-lock"), ...args]
      const result = spawnSync(cmd[0], cmd.slice(1), { env, encoding: "utf8", timeout: 20000 })
      if (result.error) throw result.error
      assert.equal(result.status, 0, result.stderr)
      assert.equal(result.stdout, "")
    })
  }
}
