// Offline adapter audit. Only the trusted staged compiler and runtime run in V8.
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import { hostPolicy } from "../../studio/site/worker/policy.mjs"
import { candidate, compile, invoke } from "../../studio/site/worker/wasm.mjs"

const site = process.argv[2] ?? "target/sites/watt-studio"
const frame = 1 << 20
const budget = 8 * frame
const charge = 1024
const record = 1024
const remaining = budget - charge - record
const limit = "compiler: Tool I/O limit or invalid request"
const exhausted = "compiler: Tool I/O budget exhausted"

function staged(name) {
  const bytes = readFileSync(join(site, "worker", name + ".wasm"))
  console.log(name, createHash("sha256").update(bytes).digest("hex"))
  return new WebAssembly.Module(bytes)
}

console.log("Node", process.version)
const { compiler, runtime } = hostPolicy({ compiler: staged("compiler"), runtime: staged("runtime") }, {})
const assemble = text => compile(compiler, { "probe.wat": text }, "probe.wat")
const program = assemble('(module (func (export "π") (result i32) i32.const 42))')
const tool = assemble(readFileSync(new URL("transfer.wat.txt", import.meta.url), "utf8"))
const args = ["probe.wasm", "μ"]
const dirs = Array.from({ length: 30 }, (_, i) => "d" + i)
const files = { λ: new TextEncoder().encode("prior"), e: new Uint8Array() }

// Each check includes a fresh invocation at the boundary after rejection.
function boundary(name, at, message, run) {
  run(at - 1)
  run(at)
  assert.throws(() => run(at + 1), { name: "Error", message })
  run(at)
  console.log(name, at - 1, at, "accepted,", at + 1, message, "recovered", at)
}

// A custom section with an empty name changes only the binary byte count.
// Both tested ranges need a three-byte unsigned LEB for the section size.
function padded(code, length) {
  const n = length - code.length - 4
  assert(n >= 16384 && n < 2097152)
  const bytes = new Uint8Array(length)
  bytes.set(code)
  bytes.set([0, (n & 127) | 128, ((n >> 7) & 127) | 128, n >> 14, 0], code.length)
  return bytes
}

const isolated = 5, mounted = 6, source = 2
const stream = 0, file = 1, stdinEOF = 2, mountedEOF = 3, missing = 4
function transfer(role, op, length, count = 1, code = tool, snapshot = files) {
  const stdin = Buffer.alloc(record)
  stdin.writeUInt32LE(op, 0)
  stdin.writeUInt32LE(length, 4)
  stdin.writeUInt32LE(count, 8)
  const prior = role === mounted ? structuredClone(snapshot) : undefined
  let result
  try {
    result = candidate(runtime, code, args, role === mounted ? snapshot : {}, [],
      role, stdin, role === mounted ? dirs : [])
  } finally {
    // A successful call proposes writes separately. Even a failed pack must
    // leave the caller's original bytes intact.
    if (prior) assert.deepEqual(snapshot, prior)
  }
  const size = length * count
  if (role === source) {
    assert.deepEqual(result, { output: "x".repeat(size), calls: [], writes: new Map() })
    return
  }
  const stdout = op === stream ? "x".repeat(size) : ""
  const writes = new Map()
  if (op === file) writes.set("λ", new Uint8Array(size).fill(120))
  assert.deepEqual(result, { stdout, stderr: "", status: 0, writes })
}

boundary("program input bytes", frame, "Module exceeds 1 MiB", size => {
  const bytes = padded(program, size - Buffer.byteLength("π"))
  assert.equal(invoke(runtime, bytes, undefined, "π"), "42")
})
boundary("private code bytes", 128 << 10, limit, size => {
  transfer(isolated, stream, 1, 1, padded(tool, size))
})
// The final two file pairs include the payload's own four-byte prefix.
const fixed = [tool, Buffer.alloc(record), ...args, ...dirs, "λ", "", "e", ""]
  .reduce((n, field) => n + 4 + Buffer.byteLength(field), 0)
boundary("private snapshot bytes", frame, "compiler: snapshot exceeds 1 MiB", size => {
  transfer(mounted, stream, 1, 1, tool, { ...files, λ: new Uint8Array(size - fixed) })
})
boundary("tool log frame bytes", frame, limit, n => transfer(source, stream, n - 8))
boundary("isolated stream frame bytes", frame, limit, n => transfer(isolated, stream, n - 9))
boundary("mounted result bytes", frame, limit, n => transfer(mounted, file, n - 9 - 8 - Buffer.byteLength("λ")))

// The record emptied stdin. An ordinary EOF charges zero payload bytes.
boundary("empty writes", remaining / charge, exhausted, n => transfer(isolated, stream, 0, n))
boundary("stdin EOF reads", remaining / charge, exhausted, n => transfer(isolated, stdinEOF, 1024, n))
// Even an unsuccessful open scans the snapshot. A mounted read charges
// the requested length. One successful open precedes the EOF sequence.
const open = charge + 32 * (Object.keys(files).length + dirs.length)
boundary("missing path opens", remaining / open, exhausted, n => transfer(mounted, missing, 0, n))
boundary("mounted EOF reads", (remaining - open) / (charge + 1024), exhausted,
  n => transfer(mounted, mountedEOF, 1024, n))
