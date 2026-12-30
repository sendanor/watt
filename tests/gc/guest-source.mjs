// This historical comparison predates ordinary GC support. Read only the
// reviewed Git blob, without fetching or replacing the current compiler.
import { execFileSync } from "node:child_process"
import assert from "node:assert/strict"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"

function pinned(label, bytes, expected) {
  const actual = createHash("sha256").update(bytes).digest("hex")
  assert.equal(actual, expected, label + " differs from the reviewed source")
  return bytes.toString("utf8")
}

function anchor(source, text) {
  const start = source.indexOf(text)
  assert.ok(text && start >= 0, "missing source anchor")
  assert.equal(source.indexOf(text, start + 1), -1, "ambiguous source anchor")
  return start
}

// Match only against the untouched input. A replacement cannot introduce
// another match, overlap earlier edits or change the order of the edits.
function extend(source, fixture) {
  const edits = fixture.split(";; @match\n").slice(1)
  assert.equal(edits.length, 13)
  let cursor = 0
  let result = ""
  for (const edit of edits) {
    const parts = edit.split(";; @with\n")
    assert.equal(parts.length, 2)
    const [before, after] = parts
    const start = anchor(source, before)
    assert.ok(start >= cursor, "overlapping or unordered source anchors")
    result += source.slice(cursor, start) + after
    cursor = start + before.length
  }
  return result + source.slice(cursor)
}

const read = file => readFileSync(new URL(file, import.meta.url))
const original = execFileSync("git", [
  "--no-replace-objects", "--no-lazy-fetch", "cat-file", "blob",
  "24e92568a7e1962dd9feff500bca3b6ddf638feaf32f95e10938368d5861205e",
], { cwd: new URL(".", import.meta.url) })
const inputs = [original, read("guest-compiler.watt.txt"), read("guest-type-layout-probe.watt.txt")]

export function guestSources() {
  return reconstruct(...inputs)
}

// Pin the closed trial, private compiler and identity probe derived from
// 80870414. The saved 443923d binary pair has separate pins in guest-dispatch.mjs.
function reconstruct(ordinary, helpers, probe) {
  const source = pinned("ordinary compiler", ordinary,
    "fa7f87cf0f2e0d2695d1a1cf46d1341ab413e2fe17a240b43f28747734f4c00c")
  const fixture = pinned("GC fixture", helpers,
    "b1264be7c2ac542ddeb0499f082c5f0a66a4771ee53f775ccb60b4a10daa1c9e")
  const probes = pinned("identity probe", probe,
    "0249fbeb89c1f350fc99f09df386b0254afe59e96843432cf75753151add44b5")
  const closed = pinned("closed trial", extend(source, fixture),
    "1c181624d4565717826007fa19417e6505d552faeee52f7624cf879afdf64b17")
  const gate = "(global $private-gc-build i32 (i32.const 0))"
  anchor(closed, gate)
  const privateSource = pinned("private compiler", closed.replace(gate, gate.replace("const 0", "const 1")),
    "6391e38bd99cb4da9ca15f42ac5570e4b84b67a731119abae4b6c82fd6d53693")
  const end = anchor(privateSource, "\n)\n\n;; @copyright")
  const instrumented = pinned("test compiler", privateSource.slice(0, end) + "\n" + probes + privateSource.slice(end),
    "5abf0f24b0966521c31c7980a780fbe0458e61bfd3493640c6db10ee25f32110")
  return { source, privateSource, instrumented }
}

// Verify the fixture independently of any compiler or native build.
if (import.meta.main) {
  const { source, privateSource, instrumented } = guestSources()
  assert.ok(!source.includes("$private-gc-build"))
  assert.ok(!privateSource.includes("gc_canonical_reference_probe"))
  assert.ok(instrumented.includes("gc_canonical_reference_probe"))
  const fixture = inputs[1].toString("utf8")
  const first = fixture.split(";; @match\n")[1].split(";; @with\n")[0]
  assert.throws(() => extend(source + first, fixture), /ambiguous source anchor/)
  assert.throws(() => extend(source.replace(first, ""), fixture), /missing source anchor/)
  for (const [index, input] of inputs.entries()) {
    const changed = [...inputs]
    changed[index] = Buffer.from(input)
    changed[index][0] ^= 1
    assert.throws(() => reconstruct(...changed), /differs from the reviewed source/)
  }
  console.log("PASS ordinary compiler, 13 anchors, closed trial, private compiler, identity probe and drift checks")
}
