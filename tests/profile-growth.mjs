import assert from "node:assert/strict"
import { createHash } from "node:crypto"

// Independent reader for the small unsigned fields and records emitted by
// this fixture. A truncated varint or a length outside its record is invalid.
function fields(bytes) {
  let at = 0
  function uint() {
    let n = 0
    for (let factor = 1; factor <= 2 ** 49 && at < bytes.length; factor *= 128) {
      const b = bytes[at++]
      n += (b & 127) * factor
      assert.ok(Number.isSafeInteger(n))
      if (b < 128) return n
    }
    assert.fail("invalid pprof integer")
  }
  const out = {}
  while (at < bytes.length) {
    const key = uint()
    const column = out[key >> 3] ??= []
    if ((key & 7) === 0) column.push(uint())
    else {
      assert.equal(key & 7, 2)
      const length = uint()
      assert.ok(at + length <= bytes.length)
      column.push(bytes.subarray(at, at + length))
      at += length
    }
  }
  return out
}

function checkSamples(profile, { cpu, sites, wasm_sha256 }) {
  const { stacks } = cpu
  assert.equal(stacks.length, cpu.samples)
  assert.ok(stacks.length <= (cpu.enabled ? 4096 : 0))
  assert.equal(cpu.unattributed, stacks.filter(stack => stack[0] == null).length)
  const wire = fields(profile)
  const strings = wire[6].map(s => s.toString())
  assert.ok(wire[13].some(id => strings[id].includes(wasm_sha256)))
  assert.equal(strings[wire[14][0]], stacks.length ? "samples" : "instructions")
  const records = wire[2].map(fields)
  assert.equal(records.length, sites.length + stacks.length)
  assert.equal(wire[4].length, sites.length + 1)
  sites.forEach((site, i) => {
    const location = fields(wire[4][i + 1])
    assert.deepEqual(location[1], [i + 2])
    assert.deepEqual(location[3], [site.offset])
    assert.deepEqual(records[i][1], [i + 2])
    const counts = [site.hits, (site.growth_pages ?? 0) * 65536]
    if (stacks.length) counts.push(0)
    assert.deepEqual(records[i][2], counts)
    assert.equal(site.exclusive, stacks.filter(stack => stack[0] === i).length)
    assert.equal(site.inclusive, stacks.filter(stack => stack.includes(i)).length)
  })
  stacks.forEach((stack, i) => {
    assert.ok(stack.length <= 64)
    const ids = stack.map(id => {
      if (id === null) return 1
      assert.ok(Number.isInteger(id) && sites[id])
      return id + 2
    })
    const record = records[sites.length + i]
    assert.deepEqual(record[1], ids.length ? ids : [1])
    assert.deepEqual(record[2], [0, 0, 1])
  })
}

// Each host may use different instruction offsets and collect different
// stacks. Compare against its own unchanged binary and decoded pprof.
export function checkGrowth(profile, report, original, enabled) {
  assert.equal(report.format, "watt.profile.v2")
  assert.deepEqual(report.signature, { params: ["i32", "i32"], results: ["i64"] })
  assert.deepEqual(report.args, ["0x00000001", "0x00000029"])
  assert.deepEqual(report.results, [["0x000000000000002a"], ["0x0000000000000028"]])
  assert.equal(report.cpu.requested, enabled)
  assert.equal(report.cpu.enabled, enabled)
  assert.equal(report.wasm_sha256, createHash("sha256").update(original).digest("hex"))
  assert.equal(report.instructions, 10)
  assert.equal(report.growth_bytes, 65536)
  assert.deepEqual(report.sites.map(s => original[s.offset]), [0x20, 0x40, 0x20, 0x6a, 0xac])
  assert.deepEqual(report.sites.map(s => s.growth_pages), [null, 1, null, null, null])
  assert.ok(report.sites.every(s => s.hits === 2))
  checkSamples(profile, report)
}
