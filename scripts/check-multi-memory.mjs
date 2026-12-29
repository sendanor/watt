// WATT-063. See tests/multi-memory/README.md for the opt-in compiler checks.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const [mode = "--reference", first, second, ...extra] = process.argv.slice(2)
const compare = ["--baseline", "--candidate", "--guest"].includes(mode)
assert.ok(!extra.length && (compare || mode === "--meter" ? first && second : mode === "--reference" && !first),
  "Expected --reference, --baseline C1 C3, --guest C1 C3, --candidate C1 C3 or --meter OLD.wasm NEW.wasm")
const cli = resolve(process.env.WATT || "target/debug/watt")
const env = { ...defaultHostEnv, RAYON_NUM_THREADS: "1" }
delete env.WATT_BUILD_CACHE_DIR
delete env.WATT_TEST_CACHE_DIR
const digest = bytes => createHash("sha256").update(bytes).digest("hex")
const page = 65536
const multi = ["pair", "vectors", "imported"]
const valid = ["scalar", "zero", ...multi]
// Locate the offending declaration or instruction, including its immediates.
const invalid = {
  "bad-zero": "memory.size 1",
  "bad-index": "i32.load 2",
  "bad-source": "memory.copy 1 2",
  "bad-destination": "memory.copy 2 0",
  "bad-segment": "(data (memory 2)",
  "bad-import": "(memory 2 1)",
  "bad-align": "i32.store16 $right align=4",
  "bad-lane": "v128.store8_lane 1 align=2",
}

function trap(exports, invoke) {
  const snapshot = () => [exports.left, exports.right].map(memory => digest(new Uint8Array(memory.buffer)))
  const before = snapshot()
  assert.throws(invoke, WebAssembly.RuntimeError)
  assert.deepEqual(snapshot(), before, "A trapping operation changed memory")
}

function checkPair(e) {
  const { left, right } = e
  assert.notEqual(left, right)
  // Independent expected images also catch writes to the wrong memory.
  const a = Buffer.alloc(page)
  const b = Buffer.alloc(page)
  a.set([17, 18], 5)
  b.set([25, 26], 5)
  assert.ok(a.equals(new Uint8Array(left.buffer)) && b.equals(new Uint8Array(right.buffer)))
  assert.equal(e.main(), 42)
  b.set([17, 18], 15)
  e.patch()
  a.set([170, 187], 8)
  b.set([7, 7], 8)
  b.set([170, 187], 20)
  trap(e, e.patch) // data.drop consumed the passive segment
  assert.equal(e.word(), 0x12345678)
  b.set([120, 86, 52, 18], 131)
  assert.equal(e.pages(), 0)
  trap(e, e.edge)
  assert.equal(e.grow(), 1)
  assert.equal(e.pages(), 1)
  e.edge()
  const grown = Buffer.concat([b, Buffer.alloc(page)])
  grown.set([120, 86], page - 1)
  assert.equal(e.grow(), -1)
  assert.equal(e.fixed(), -1)
  trap(e, e.badSource)
  trap(e, e.badDestination)
  assert.ok(a.equals(new Uint8Array(left.buffer)) && grown.equals(new Uint8Array(right.buffer)))
}

function checkVectors(e) {
  const vector = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 42]
  assert.equal(e.main(), 42)
  e.lane()
  e.edge(page - 16)
  trap(e, () => e.edge(page - 15))
  const a = Buffer.alloc(page)
  const b = Buffer.alloc(page)
  a.set(vector, 3)
  a[19] = 42
  b.set(vector, 131)
  b[149] = 42
  b.set(vector, page - 16)
  assert.ok(a.equals(new Uint8Array(e.left.buffer)) && b.equals(new Uint8Array(e.right.buffer)))
}

function observe(name, bytes, imports) {
  const module = new WebAssembly.Module(bytes)
  if (name === "imported") {
    assert.deepEqual(WebAssembly.Module.imports(module), [{ module: "host", name: "bytes", kind: "memory" }])
    const bind = bytes => new WebAssembly.Instance(module, { host: { bytes } }).exports
    for (const [initial, maximum] of [[0, 2], [1, 3]]) {
      assert.throws(() => bind(new WebAssembly.Memory({ initial, maximum })), WebAssembly.LinkError)
    }
    const input = new WebAssembly.Memory({ initial: 1, maximum: 2 })
    new Uint8Array(input.buffer)[0] = 17
    const e = bind(input)
    assert.equal(e.input, input)
    assert.notEqual(e.local, input)
    assert.equal(new Uint8Array(input.buffer)[0], 17)
    assert.equal(new Uint8Array(e.local.buffer)[0], 25)
    assert.equal(e.main(), 42)
    return
  }
  const e = new WebAssembly.Instance(module, imports).exports
  if (name === "pair") return checkPair(e)
  if (name === "vectors") return checkVectors(e)
  assert.equal(e.main(), 42)
  assert.deepEqual([...new Uint8Array(e.bytes.buffer, 5, 5)], [40, 0, 0, 0, 42])
}

// Exercise the exact same values, traps and full memory images after rewriting.
// The driver accepts closed, validated binaries only.
function meters() {
  const load = path => new WebAssembly.Instance(new WebAssembly.Module(readFileSync(path))).exports
  const before = load(first)
  const after = load(second)
  for (const name of ["scalar", "zero", "pair", "vectors"]) {
    const bytes = read(name + ".wasm")
    for (const method of ["instrument", "trace"]) {
      const rewrite = meter => {
        const data = new Uint8Array(meter.memory.buffer)
        data.set(bytes)
        const length = meter[method](bytes.length)
        return data.slice(2097152, 2097152 + length)
      }
      const copy = rewrite(after)
      if (!multi.includes(name)) assert.deepEqual(copy, rewrite(before))
      const ticks = []
      observe(name, copy, { watt: { tick: id => ticks.push(id) } })
      assert.equal(ticks.length > 0, method === "trace")
      console.log(method, name, digest(copy))
    }
  }
}

const cases = [...valid, ...Object.keys(invalid)]
const dir = mkdtempSync(join(tmpdir(), "watt-multi-memory-"))
const read = file => readFileSync(join(dir, file))
function run(command, args, expected = 0) {
  const result = spawnSync(command, args, { cwd: dir, env, timeout: 30000, encoding: "utf8" })
  if (result.error) throw result.error
  assert.equal(result.status, expected, args.join(" ") + "\n" + result.stderr)
  if (expected) {
    assert.ok(result.stderr.trim())
    assert.equal(result.stdout, "")
  }
  return result
}

// Check the actual memory immediates, including alignment hints that have
// no observable effect on a successful access. Type numbering may differ.
function instructions(file) {
  const wat = run("wasm2wat", ["--enable-multi-memory", "--no-debug-names", file]).stdout
  return wat.split("\n").filter(line => line.startsWith("    "))
}

function reference(name) {
  const file = name + ".wat"
  const binary = name + ".wasm"
  const text = readFileSync(new URL("../tests/multi-memory/" + file + ".txt", import.meta.url))
  writeFileSync(join(dir, file), text)
  const bad = name in invalid
  const args = ["--enable-multi-memory", file, "-o", binary]
  const { stderr } = run("wat2wasm", args, bad ? 1 : 0)
  if (bad) {
    const reason = name === "bad-import" ? /max pages/ :
      ["bad-align", "bad-lane"].includes(name) ? /alignment/ : /memory variable out of range/
    assert.match(stderr, reason)
    // Keep an invalid prebuilt module to exercise binary validation too.
    run("wat2wasm", ["--no-check", ...args])
  }
  run("wasm-validate", ["--enable-multi-memory", binary], bad ? 1 : 0)
  const bytes = read(binary)
  assert.equal(WebAssembly.validate(bytes), !bad)
  if (!bad) {
    run("wasm-validate", [binary], multi.includes(name) ? 1 : 0)
    observe(name, bytes)
  }
  console.log("WABT", name, bad ? "invalid" : "valid", digest(text), digest(bytes))
}

async function guestBuilder(path) {
  const { WASI } = await import("node:wasi")
  const module = new WebAssembly.Module(readFileSync(path))
  return args => {
    const stderr = openSync(join(dir, "errors"), "w")
    try {
      const wasi = new WASI({
        version: "preview1", args: ["compiler", ...args], returnOnExit: true, preopens: { "/home": dir }, stderr,
      })
      const status = wasi.start(new WebAssembly.Instance(module, wasi.getImportObject()))
      return { status, stderr: read("errors").toString() }
    } finally {
      closeSync(stderr)
    }
  }
}

function checkSite(name, stage, diagnostic) {
  const text = read(name + ".wat")
  const offset = Number(/near byte (\d+)/.exec(diagnostic)?.[1])
  if (mode === "--baseline" && name !== "bad-import") {
    // At the old profile boundary the second declaration masks deeper errors.
    const expected = name === "bad-zero"
      ? text.indexOf(stage === "C0" ? "func" : "1))")
      : text.lastIndexOf("\n  (memory ") + 3
    assert.equal(offset, expected, diagnostic)
    return offset
  }
  const site = invalid[name]
  const start = text.indexOf(site)
  assert.ok(start >= 0 && offset >= start && offset < start + site.length, diagnostic)
  return offset
}

function checkHost(name, binary, bad) {
  const check = run(cli, ["check", binary], bad ? 2 : 0)
  if (bad) assert.match(check.stderr, /invalid WebAssembly/)
  if (valid.includes(name)) {
    const unbound = name === "imported"
    const result = run(cli, ["run", binary], bad || unbound ? 2 : 0)
    if (bad) assert.match(result.stderr, /multiple memories/)
    else if (unbound) assert.match(result.stderr, /\bimports?\b/i)
    else assert.equal(result.stdout, "42\n")
    if (!bad && name === "pair") {
      assert.match(run(cli, ["run", binary, "--invoke", "badSource"], 2).stderr, /out of bounds/)
    }
  }
}

// Stress adjacent symbol slots without instantiating the 100-memory module.
function guestBindings(stage, build) {
  const previous = read("scalar.wasm")
  const compile = (text, rejectedAt) => {
    writeFileSync(join(dir, "bindings.watt"), text)
    writeFileSync(join(dir, "out.wasm"), previous)
    const { status, stderr } = build(["build", "bindings.watt", "-o", "out.wasm"])
    assert.equal(status, rejectedAt ? 2 : 0, stage + "\n" + stderr)
    const bytes = read("out.wasm")
    if (rejectedAt) {
      assert.deepEqual(bytes, previous)
      assert.equal(Number(/near byte (\d+)/.exec(stderr)?.[1]), text.lastIndexOf(rejectedAt), stderr)
      return stderr
    } else {
      assert.notDeepEqual(bytes, previous)
      run("wasm-validate", ["--enable-multi-memory", "out.wasm"])
      return bytes
    }
  }
  // This was rejected by the former single-memory profile. Check the
  // first memory and the import minimum against the actual JS linker.
  const declared = compile('(module (import "state" "m" (memory 1)) (memory 1))')
  const module = new WebAssembly.Module(declared)
  assert.deepEqual(WebAssembly.Module.imports(module), [{ module: "state", name: "m", kind: "memory" }])
  const state = { m: new WebAssembly.Memory({ initial: 1 }) }
  new WebAssembly.Instance(module, { state })
  assert.throws(() => new WebAssembly.Instance(module, { state: { m: new WebAssembly.Memory({initial: 0}) } }), WebAssembly.LinkError)
  const named = compile(String.raw`(module
    (memory $first (data "\11"))
    (table $last 1 funcref)
    (memory $last (data "\19"))
    (export "tab" (table $last)) (export "bytes" (memory $last))
    (func (export "main") (result i32)
      (i32.add (i32.load8_u $first (i32.const 0)) (i32.load8_u $last (i32.const 0)))))`)
  const exports = new WebAssembly.Instance(new WebAssembly.Module(named)).exports
  assert.equal(exports.main(), 42)
  assert.equal(exports.tab.length, 1)
  assert.equal(new Uint8Array(exports.bytes.buffer)[0], 25)
  const full = '(module (import "host" "bytes" (memory 0))' + "(memory 0)".repeat(98) + "(memory $last 0)"
  compile(full + "(func (result i32) memory.size $last))")
  assert.match(instructions("out.wasm").join("\n"), /memory\.size 99\b/)
  compile(full + "(memory 0))", "(memory")
  compile("(module (memory $same 0) (memory $same 0))", "$same")
  compile("(module (memory 0) (table $other 0 funcref) (func (result i32) memory.size $other))", "$other")
  // The implicit memory of a typed borrow must have its own initial pages.
  const borrow = `(module (memory 1) (memory 0)
    (record $R (field $x i32))
    (func (export "read") (param $offset i32) (result i32)
      (with-object $r $R 0 4 (result i32)
        (record.get $R $x (object.addr $r (local.get $offset))))))`
  const { read: field } = new WebAssembly.Instance(new WebAssembly.Module(compile(borrow))).exports
  assert.equal(field(0), 0)
  assert.throws(() => field(1), WebAssembly.RuntimeError)
  const reversed = borrow.replace("(memory 1) (memory 0)", "(memory 0) (memory 1)")
  assert.match(compile(reversed, "4 (result"), /OBJECT_BOUNDS/)
  console.log(stage, "table and memory names, inline data, 100/101 declarations, memory zero borrows")
}

async function compilers() {
  const baseline = mode === "--baseline"
  const stages = new Map()
  if (mode !== "--guest") stages.set("C0", (args, status) => run(cli, args, status))
  stages.set("C1", await guestBuilder(first))
  stages.set("C3", await guestBuilder(second))
  for (const name of cases) {
    const bad = name in invalid || (baseline && multi.includes(name))
    const binary = name + ".wasm"
    if (stages.has("C0")) checkHost(name, binary, bad)
    // Seed a different module so a successful no-op cannot pass by accident.
    const previous = read(name === "zero" || name === "scalar" ? "vectors.wasm" : "scalar.wasm")
    for (const [stage, build] of stages) {
      writeFileSync(join(dir, "out.wasm"), previous)
      const args = ["build", name + ".wat", "-o", "out.wasm"]
      const { status, stderr } = build(args, bad ? 2 : 0)
      assert.equal(status, bad ? 2 : 0, stage + " " + name + "\n" + stderr)
      const bytes = read("out.wasm")
      if (bad) {
        assert.deepEqual(bytes, previous, stage + " overwrote output on rejection")
        const offset = checkSite(name, stage, stderr)
        console.log(stage, name, "rejected at byte", offset, "retained", digest(bytes))
      } else {
        observe(name, bytes)
        assert.deepEqual(instructions("out.wasm"), instructions(binary), stage + " " + name)
        if (!multi.includes(name)) {
          const scalar = stage === "C0" ? "42a5b140e3a05ae2c00321fd0ad1f0a42dffd0bcfee53873e084007fd4b0920f"
            : "c480896d9e7d582e8968da17d616190b2ac17e086faee070f681af0024955a30"
          assert.equal(digest(bytes), scalar, stage + " changed the scalar output")
        }
        console.log(stage, name, "built", digest(bytes))
      }
    }
  }
  if (!baseline) {
    for (const [stage, build] of stages) if (stage !== "C0") guestBindings(stage, build)
  }
}

try {
  console.log(mode, process.version, run("wat2wasm", ["--version"]).stdout.trim())
  for (const name of cases) reference(name)
  assert.deepEqual(read("zero.wasm"), read("scalar.wasm"))
  if (compare) await compilers()
  if (mode === "--meter") meters()
  console.log("PASS", mode, valid.length, "valid and", Object.keys(invalid).length, "invalid reference modules")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
