// Same-run test fixture reuse only. The main compat gate always independently
// builds and validates C1/C2/C3 first; standalone boundary suites still rebuild.
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { spawnSync } from "node:child_process"
import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readFileSync,
  realpathSync, writeFileSync, writeSync } from "node:fs"
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path"
import { fileURLToPath } from "node:url"
import { defaultHostEnv } from "./default-host-env.mjs"

const hash = bytes => createHash("sha256").update(bytes).digest("hex")
const regular = path => {
  assert(lstatSync(path).isFile(), `Expected regular fixture file: ${path}`)
  return readFileSync(path)
}
const same = (a, b) => assert.deepEqual(a, b, "Shared compatibility fixture changed")

// The standalone boundary scripts deliberately use defaultHostEnv. The main
// fixed point must have run with those same grants and no artifact/result cache.
// A different environment is a reason to run the original setup, not to reuse.
function eligible() {
  if (process.env.WATT_BUILD_CACHE_DIR || process.env.WATT_TEST_CACHE_DIR) return false
  return !Object.keys(process.env).some(key => key.startsWith("WATT_") &&
    !key.startsWith("WATT_COMPAT_") && process.env[key] !== defaultHostEnv[key])
}

function settings() {
  // Hash settings instead of publishing their values. The WASI fixed-point
  // invocation intentionally does not inherit system PATH in either mode.
  const keys = Object.keys(defaultHostEnv).filter(key =>
    (key.startsWith("WATT_") && !key.startsWith("WATT_COMPAT_")) ||
    ["PATH", "RAYON_NUM_THREADS", "RUST_TEST_THREADS"].includes(key))
  return hash(JSON.stringify(keys.sort().map(key => [key, defaultHostEnv[key]])))
}

function runRoot(root, work) {
  const absolute = realpathSync(work)
  assert.equal(absolute, resolve(work), "Expected a physical compatibility scratch directory")
  assert.equal(dirname(absolute), join(realpathSync(root), "target"))
  assert.match(basename(absolute), /^compat\.[A-Za-z0-9]{8}$/)
  assert.equal(absolute, realpathSync(process.env.TMPDIR || "."))
  assert.equal(regular(join(absolute, ".watt-test-owner")).toString(), "watt-test-v1\n")
  const lock = join(absolute, ".watt-test-lock")
  assert(lstatSync(lock).isFile())
  // The actual compat parent still holds its private advisory lock. A stale
  // marker after a killed run is not proof of same-run ownership.
  const probe = spawnSync("flock", ["-n", "-E", "73", lock, "true"],
    { env: defaultHostEnv, timeout: 60000 })
  assert.equal(probe.status, 73, "Expected the compatibility scratch lock to be held")
  return absolute
}

function sources(root, work) {
  const compiler = regular(join(root, "bootstrap/compiler.watt"))
  const shell = regular(join(root, "bootstrap/shell.watt"))
  same(compiler, regular(join(work, "compiler.watt")))
  // Do not assume a two-file source identity when future source imports exist.
  // A conservative false positive only selects the independent setup.
  if ([compiler, shell].some(bytes => /\(\s*import-source(?:\s|\))/u.test(bytes.toString()))) return null
  return { compiler, shell }
}

function inputIdentity(watt, inputs) {
  return { host: hash(regular(watt)), settings: settings(),
    compilerSource: hash(inputs.compiler), shellSource: hash(inputs.shell) }
}

// Pin before the main compiler builds. A later source or host replacement
// cannot authenticate artifacts produced before that replacement.
export function pinBootstrap(root, watt, directory) {
  if (!eligible()) return false
  let work
  try { work = runRoot(root, directory) } catch { return false }
  const inputs = sources(root, work)
  if (!inputs) return false
  writeFileSync(join(work, "bootstrap-inputs.json"), JSON.stringify(inputIdentity(watt, inputs)) + "\n", { flag: "wx" })
  return true
}

function fixedPoint(watt, work, inputs) {
  assert(inputs, "Shared compatibility fixture requires standalone compiler and shell sources")
  const input = inputIdentity(watt, inputs)
  same(JSON.parse(regular(join(work, "bootstrap-inputs.json"))), input)
  const c1 = regular(join(work, "c1.wasm"))
  const c2 = regular(join(work, "c2.wasm"))
  const c3 = regular(join(work, "c3.wasm"))
  same(c2, c3)
  for (const bytes of [c1, c2, c3]) assert(WebAssembly.validate(bytes), "Invalid bootstrap Wasm")
  return { input, c1: hash(c1), c2: hash(c2), c3: hash(c3), compiler: c3 }
}

export function sealBootstrap(root, watt, directory) {
  const work = runRoot(root, directory)
  const { compiler, ...fixed } = fixedPoint(watt, work, sources(root, work))
  writeFileSync(join(work, "bootstrap-fixedpoint.json"), JSON.stringify(fixed) + "\n", { flag: "wx" })
}

function identity(watt, work, shared, inputs) {
  assert(eligible(), "Shared compatibility fixture requires default host grants and no caches")
  assert(inputs, "Shared compatibility fixture requires standalone compiler and shell sources")
  assert(lstatSync(shared).isDirectory(), "Expected a physical shared fixture directory")
  assert.equal(realpathSync(shared), join(work, "verified-bootstrap"))
  const { compiler, ...fixed } = fixedPoint(watt, work, inputs)
  same(JSON.parse(regular(join(work, "bootstrap-fixedpoint.json"))), fixed)
  const shell = regular(join(shared, "watt.wasm"))
  same(inputs.shell, regular(join(shared, "shell.watt")))
  assert(WebAssembly.validate(shell), "Invalid C0 shell Wasm")
  const manifest = { version: 1, ...fixed, c0Shell: hash(shell) }
  return { manifest, compiler, shell }
}

export function publishBootstrap(root, watt, directory) {
  if (!eligible()) return ""
  // lock marker is available only for owned, locked compatibility runs.
  // Without it preserve the full independent setup of both consumers.
  let work
  try { work = runRoot(root, directory) } catch { return "" }
  const inputs = sources(root, work)
  const { compiler, ...fixed } = fixedPoint(watt, work, inputs)
  same(JSON.parse(regular(join(work, "bootstrap-fixedpoint.json"))), fixed)
  const shared = join(work, "verified-bootstrap")
  mkdirSync(shared, { mode: 0o700 })
  writeFileSync(join(shared, "shell.watt"), inputs.shell, { flag: "wx" })
  // The consumer originally builds its shell with C0, not with C3.
  const result = spawnSync(watt, ["build", "shell.watt", "-o", "watt.wasm"],
    { cwd: shared, env: defaultHostEnv, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, 0, result.stderr.toString())
  const { manifest } = identity(watt, work, shared, inputs)
  writeFileSync(join(shared, "manifest.json"), JSON.stringify(manifest) + "\n", { flag: "wx" })
  return shared
}

function verifyBootstrap(root, watt, shared) {
  const work = runRoot(root, dirname(shared))
  const input = sources(root, work)
  const evidence = identity(watt, work, shared, input)
  same(JSON.parse(regular(join(shared, "manifest.json"))), evidence.manifest)
  return { ...evidence, work }
}

// Only the final --verify command may retain this proof of fixture identity.
// A failed verification throws before the telemetry file is touched. A missing
// or unwritable optional sidecar is incomplete evidence, not a gate verdict.
export function verifyAndRetainBootstrap(root, watt, shared, path = process.env.WATT_COMPAT_TIMING_FILE) {
  const { manifest, work } = verifyBootstrap(root, watt, shared)
  if (!path || !isAbsolute(path)) return false
  let fd
  try {
    // Do not create a new destination or retain evidence in disposable scratch.
    // The timing initializer has already exclusively created a private file.
    const location = relative(work, realpathSync(path))
    if (!location || (location !== ".." && !location.startsWith(".." + sep))) return false
    if (!lstatSync(path).isFile()) return false
    fd = openSync(path, constants.O_WRONLY | constants.O_APPEND | constants.O_NOFOLLOW | constants.O_NONBLOCK)
    const info = fstatSync(fd)
    if (!info.isFile() || (info.mode & 0o077) !== 0 || info.uid !== process.getuid()) return false
    // No raw settings, environment values, locations or build output. The
    // actual verification checked all of them where applicable before append.
    const row = { kind: "compat-bootstrap-verified", version: manifest.version,
      c0: manifest.input.host, compilerSource: manifest.input.compilerSource,
      shellSource: manifest.input.shellSource, c1: manifest.c1, c2: manifest.c2,
      c3: manifest.c3, c0Shell: manifest.c0Shell,
      fixedPointEqual: manifest.c2 === manifest.c3, settingsMatched: true }
    const line = Buffer.from(JSON.stringify(row) + "\n")
    // One append operation: a short write leaves incomplete telemetry, not a
    // fabricated successful observation. No test stdout or stderr is changed.
    return writeSync(fd, line) === line.length
  } catch {
    return false
  } finally {
    if (fd !== undefined) {
      try { closeSync(fd) } catch { /* Optional evidence cannot change the gate result. */ }
    }
  }
}

export function copyBootstrap(root, watt, work) {
  const shared = process.env.WATT_COMPAT_BOOTSTRAP
  if (!shared) return false
  assert.equal(process.env.WATT_COMPAT_REUSE, "1", "Shared fixture reuse was not enabled")
  const evidence = verifyBootstrap(root, watt, shared)
  assert.equal(dirname(realpathSync(work)), evidence.work, "Expected a fresh private boundary scratch directory")
  // Copy the verified byte snapshots, never link mutable files from the gate.
  writeFileSync(join(work, "compiler.wasm"), evidence.compiler, { flag: "wx" })
  writeFileSync(join(work, "watt.wasm"), evidence.shell, { flag: "wx" })
  return true
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const root = resolve(import.meta.dirname, "..")
  const watt = resolve(process.env.WATT || join(root, "target/debug/watt"))
  if (process.argv[2] === "--pin") {
    if (!pinBootstrap(root, watt, process.argv[3]))
      console.error("Shared compatibility bootstrap unavailable: using independent setup.")
  } else if (process.argv[2] === "--seal") {
    sealBootstrap(root, watt, process.argv[3])
  } else if (process.argv[2] === "--verify") {
    verifyAndRetainBootstrap(root, watt, process.argv[3])
  } else {
    const shared = publishBootstrap(root, watt, process.argv[2])
    if (shared) console.log(shared)
    else console.error("Shared compatibility bootstrap unavailable: using independent setup.")
  }
}
