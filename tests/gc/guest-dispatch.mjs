// Run only in an isolated checkout with an explicitly selected seed CLI.
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { isAbsolute, join } from "node:path"
import { WASI } from "node:wasi"
import { defaultHostEnv } from "../../scripts/default-host-env.mjs"
import { guestSources } from "./guest-source.mjs"

const cli = process.env.WATT
const args = process.argv.slice(2)
const operator = args[1]
const keep = args[2] === "--keep-guest-pair" ? args[3] : undefined
const saved = args[2] === "--guest-pair" ? args[3] : undefined
const rejectionsOnly = args[4] === "--compare-rejections"
if (args.length) {
  assert.ok(args.length === 2 || args.length === 4 || (args.length === 5 && saved && rejectionsOnly))
  assert.equal(args[0], "--compare-operator")
  assert.ok(isAbsolute(operator), "use an absolute path to watt-native-profile")
  if (args.length >= 4) {
    assert.ok(keep || saved, "expected --keep-guest-pair or --guest-pair")
    assert.ok(isAbsolute(args[3]), "use an absolute directory for private compiler artifacts")
  }
}
if (!saved) assert.ok(cli && isAbsolute(cli), "set WATT to the absolute path of the reviewed seed CLI")
const c1Digest = "d1a9a823d9d7e13e463cc74bab853dd76570489426c673c570e3268a7dc68a73"
const c3Digest = "abd455a118582d34ab3971dc2a3c50d12f9a471392aa6e5477005a448951666a"
const { source, privateSource, instrumented } = guestSources()
const root = mkdtempSync(join(tmpdir(), "watt-gc-dispatch-"))
const read = name => readFileSync(join(root, name))
const write = (name, data) => writeFileSync(join(root, name), data)
const digest = data => createHash("sha256").update(data).digest("hex")
const prior = Buffer.from("keep the last good output")

function compile(compiler, input, status = 0, mode = "build", rejectionByte) {
  write("entry.watt", input)
  write("out.wasm", prior)
  const fd = openSync(join(root, "stderr"), "w")
  try {
    const wasi = new WASI({
      version: "preview1", args: ["compiler", mode, "entry.watt", "-o", "out.wasm"],
      preopens: { "/home": root }, returnOnExit: true, stderr: fd,
    })
    const code = wasi.start(new WebAssembly.Instance(compiler, wasi.getImportObject()))
    const error = read("stderr").toString()
    assert.equal(code, status, mode + " " + input.slice(0, 160) + " " + error)
    const bytes = read("out.wasm")
    if (status) {
      assert.deepEqual(bytes, prior)
      if (rejectionByte !== undefined) {
        assert.equal(error, "entry.watt: compiler: invalid or unsupported source near byte " + rejectionByte + "\n")
      } else {
        assert.match(error, /near byte [0-9]+|compiler: capacity exceeded/)
      }
    } else {
      assert.equal(error, "")
      assert.ok(WebAssembly.validate(bytes))
    }
    return bytes
  } finally { closeSync(fd) }
}

function generations(label, program) {
  write("compiler.watt", program)
  const build = spawnSync(cli, ["build", "compiler.watt", "--no-cache", "-o", label + ".wasm"], {
    cwd: root, env: defaultHostEnv, timeout: 15000,
  })
  if (build.error) throw build.error
  assert.equal(build.status, 0, build.stderr.toString())
  const bytes = read(label + ".wasm")
  // Only the explicit comparison reuses the 443923d private compiler proof.
  if (operator) assert.equal(digest(bytes), c1Digest)
  const c1 = new WebAssembly.Module(bytes)
  const c2 = compile(c1, program)
  if (operator) assert.equal(digest(c2), c3Digest)
  const c3 = compile(new WebAssembly.Module(c2), program)
  assert.deepEqual(c2, c3)
  console.log(label, "C1", digest(bytes), "C2=C3", digest(c3))
  if (keep && label === "private") {
    mkdirSync(keep, { mode: 0o700 })
    for (const [file, data] of [["c1.wasm", bytes], ["c3.wasm", c3]]) {
      writeFileSync(join(keep, file), data, { mode: 0o600, flag: "wx" })
      assert.deepEqual(readFileSync(join(keep, file)), data)
    }
  }
  return [c1, new WebAssembly.Module(c3)]
}

// Pin both files before instantiating either. The saved route never rebuilds.
function savedCompilers() {
  const c1 = readFileSync(join(saved, "c1.wasm"))
  const c3 = readFileSync(join(saved, "c3.wasm"))
  assert.equal(digest(c1), c1Digest)
  assert.equal(digest(c3), c3Digest)
  console.log("saved private C1", c1Digest, "C3", c3Digest)
  return [new WebAssembly.Module(c1), new WebAssembly.Module(c3)]
}

// Compile the probe separately. Neither command compiler exposes these exports.
function checkIdentities(compilers) {
  const copies = compilers.map(c => compile(c, instrumented))
  assert.deepEqual(copies[0], copies[1])
  const wasm = new WebAssembly.Module(copies[0])
  const wasi = new WASI({ version: "preview1", returnOnExit: true })
  const { exports } = new WebAssembly.Instance(wasm, wasi.getImportObject())
  assert.equal(exports.gc_canonical_reference_probe(), 2)
  console.log("PASS canonical A/B/A identities, nullability and raw remapping", digest(copies[0]))
}

const fixture = name => readFileSync(new URL("./shared/" + name + ".wat.txt", import.meta.url), "utf8")
const entry = fixture("cells")
const packed = fixture("packed")
const immutable = fixture("immutable")
const nullable = fixture("nullable")
const mutable = fixture("mutable")
const nullTrap = fixture("null-trap")
assert.equal(immutable, packed.replace("(mut i8)", "i8"))
assert.equal(nullable, entry.replace("(struct.new $Cell (i32.const 42))", "(ref.null $Cell)"))
assert.equal(nullTrap, mutable.replace("(struct.new $Cell (i32.const 0))", "(ref.null $Cell)"))
const scalar = '(module (func (export "main") (result i32) i32.const 42))'
const typed = `(module (type $F (func (result i32)))
  (func $answer (type $F) i32.const 42) (elem declare func $answer)
  (func (export "main") (result i32) ref.func $answer call_ref $F))`
const answer = bytes => assert.equal(new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.main(), 42)
const invalid = [
  packed.replace("array.get_u", "array.get"),
  packed.replace("(mut i8)", "(mut i32)"),
  entry.replace("struct.get $Cell 0", "struct.get $Cell 1"),
  entry.replace("struct.get $Cell 0", "struct.get $Cells 0"),
  entry.replace("struct.get $Cell 0", "array.len"),
  entry.replace("(i32.const 42)", "(i64.const 42)"),
  entry.replace("(ref $Cells)", "(ref $Cell)"),
  nullable,
  entry.replace("call $read", "call $readMore"),
  entry.replace("(func $read", '(import "env" "in" (func)) (func $read'),
  entry.replace("(func $read", '(import-source "entry.watt" "main" (func $bad)) (func $read'),
  entry.replace("(call $read", "(effects) (call $read"),
  entry.replace("(call $read", "(test (expect 42)) (call $read"),
  entry + " (@unknown)",
  entry.replace("(rec", '(@custom "watt.tests.v1" "opaque") (rec'),
  ";; @coverage lines >= 50%\n" + entry,
  entry + " (module)",
  entry.replace("(func $read", Array.from({ length: 430 }, (_, i) => "(func $x" + i + ")").join(" ") + "(func $read"),
]
// Both routes receive identical source text. The operator reads a .watt
// file directly, never the guest's output. Compilation failures and a
// successfully validated module that traps must remain distinguishable.
function compareOperator(compilers) {
  const cases = [
    ["cells", entry, "42"],
    ["packed", packed, "42"],
    ["mutable", mutable, "42"],
    ["immutable", immutable, "reject", /array is immutable/],
    ["nullable", nullable, "reject", /type mismatch/],
    ["null-trap", nullTrap, "trap", /null reference/i],
    ["i31-cast", fixture("i31-cast"), "native-only"],
  ]
  // These are the opening parentheses of array.set, ref.null and i31.get_s
  // in the exact shared sources. A capacity failure is not a type rejection.
  const sites = new Map([["immutable", 270], ["nullable", 176], ["i31-cast", 154]])
  const selected = rejectionsOnly ? cases.filter(([name]) => sites.has(name)) : cases
  assert.deepEqual(selected.map(([name]) => name), rejectionsOnly
    ? ["immutable", "nullable", "i31-cast"]
    : ["cells", "packed", "mutable", "immutable", "nullable", "null-trap", "i31-cast"])
  for (const [name, text, expected, reason] of selected) {
    const file = name + ".watt"
    write(file, text)
    const result = spawnSync(operator, ["run", file, "--wasm-profile", "gc"], {
      cwd: root, env: defaultHostEnv, encoding: "utf8", timeout: 15000,
    })
    if (result.error) throw result.error
    const context = name + ": " + result.stderr
    assert.equal(read(file).toString(), text)
    assert.equal(result.status, reason ? 2 : 0, context)
    assert.equal(result.stdout, reason ? "" : "42\n", context)
    if (reason) {
      assert.match(result.stderr, reason)
      if (expected === "trap") assert.match(result.stderr, /execution failed/)
      else assert.doesNotMatch(result.stderr, /execution failed|wasm trap/)
    } else assert.equal(result.stderr, "", context)

    const denied = expected === "reject" || expected === "native-only"
    assert.equal(sites.has(name), denied)
    const pair = compilers.map(c => compile(c, text, denied ? 2 : 0, "build", sites.get(name)))
    assert.deepEqual(pair[0], pair[1], name)
    if (!denied) {
      for (const bytes of pair) {
        const { main } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
        if (expected === "trap") {
          assert.throws(main, error => error instanceof WebAssembly.RuntimeError && /null/i.test(error.message))
        } else assert.equal(main(), Number(result.stdout), name)
      }
    }
    console.log("PASS", name, "source", digest(text), "C0", reason ? expected : "42",
      "C1=C3", denied ? "reject" : expected, denied ? "near byte " + sites.get(name) + ", prior preserved" : digest(pair[0]))
  }
}

function checkDispatch() {
  const ordinary = generations("ordinary", source)
  const authorized = generations("private", privateSource)
  checkIdentities(authorized)
  for (const program of [scalar, typed]) {
    const results = [...ordinary, ...authorized].map(c => compile(c, program))
    for (const bytes of results) assert.deepEqual(bytes, results[0])
    answer(results[0])
  }
  for (const c of ordinary) compile(c, entry, 2)
  write("aggregate.watt", entry)
  const dependent = '(module (import-source "aggregate.watt" "main" (func $read (result i32))))'
  const outputs = []
  const packedOutputs = []
  const length = packed.replace("(array.get_u $A (local.get 0) (i32.const 0))",
    "(i32.add (array.len (local.get 0)) (i32.const 41))")
  for (const c of authorized) {
    answer(compile(c, length))
    const bytes = compile(c, packed)
    answer(bytes)
    packedOutputs.push(bytes)
    compile(c, immutable, 2)
    outputs.push(compile(c, entry))
    for (const mode of ["check", "target", "cover", "mapped", "bound"]) compile(c, entry, 2, mode)
    for (const input of [...invalid, dependent]) compile(c, input, 2)
    outputs.push(compile(c, entry.replaceAll("$Cell", "$Renamed")))
  }
  for (const bytes of outputs) assert.deepEqual(bytes, outputs[0])
  assert.deepEqual(packedOutputs[0], packedOutputs[1])
  console.log("PASS C1/C3 packed mutation returns 42 and immutable rejection preserves output", digest(packedOutputs[0]))
  answer(outputs[0])
  console.log("PASS private GC dispatch, scalar and typed parity, ordinary and private denials", digest(outputs[0]))
}

try {
  if (operator) compareOperator(saved ? savedCompilers() : generations("private", privateSource))
  else checkDispatch()
} finally { rmSync(root, { recursive: true, force: true }) }
