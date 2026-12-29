// Exercise opt-in hints through the actual WASI source tool entry point.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { closeSync, openSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { WASI } from "node:wasi"
// TODO WATT-130 Exercise every implemented lane, loop and byte rule on the same hosts.
const sourceTool = readFileSync(new URL("../bootstrap/source.watt", import.meta.url), "utf8")
const work = mkdtempSync(join(tmpdir(), "watt-simd-hints-"))
for (const signal of ["SIGHUP", "SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    rmSync(work, { recursive: true, force: true })
    process.kill(process.pid, signal)
  })
}

try {
  const wat = join(work, "source.wat")
  const wasm = join(work, "source.wasm")
  writeFileSync(wat, sourceTool)
  execFileSync(process.env.WAT2WASM || "wat2wasm", [wat, "-o", wasm], { stdio: "inherit" })
  const tool = new WebAssembly.Module(readFileSync(wasm))
  const run = (source, args, limit = 100) => {
    const file = join(work, "fixture.watt")
    writeFileSync(file, source)
    const out = join(work, "stdout")
    const err = join(work, "stderr")
    const stdout = openSync(out, "w")
    const stderr = openSync(err, "w")
    let status
    try {
      const wasi = new WASI({
        version: "preview1", args: ["source", ...args], preopens: { "/home": work },
        stdout, stderr, returnOnExit: true,
      })
      const instance = new WebAssembly.Instance(tool, wasi.getImportObject())
      instance.exports.watt_lint_diagnostics.value = limit
      status = wasi.start(instance)
    } finally {
      closeSync(stderr)
      closeSync(stdout)
    }
    assert.equal(readFileSync(file, "utf8"), source)
    return { status, out: readFileSync(out, "utf8"), err: readFileSync(err, "utf8") }
  }
  const lint = (source, ...options) => run(source, ["lint", "fixture.watt", ...options])
  const report = (source, options, status = 0) => {
    const result = lint(source, "--json", ...options)
    assert.equal(result.status, status, result.err)
    assert.equal(result.err, "")
    return JSON.parse(result.out)
  }

  const lane = (n, op = "i32.add", left = `$input${n}`, target = `$out${n}`) =>
    `(local.set ${target} (${op} (local.get ${left}) (local.get $base)))`
  const lanes = [0, 1, 2, 3].map(n => lane(n))
  const sources = "(param $base i32) " + [0, 1, 2, 3].map(n => `(param $input${n} i32)`).join(" ")
  const results = [0, 1, 2, 3].map(n => `(local $out${n} i32)`).join(" ")
  const fixture = ({ params = sources, locals = results, body = lanes, lead = "" } = {}) =>
    `(module ${lead}\n  ;; ≥ Four lanes\n  (func $quad ${params} (result i32 i32 i32 i32)\n    ${locals}\n    ${body.join("\n    ")}\n    local.get $out0 local.get $out1 local.get $out2 local.get $out3))`

  const code = "SIMD_I32_QUAD"
  const message = "Four independent i32.add operations use distinct destinations. Consider i32x4.add if packing costs permit."
  const spans = source => {
    const bytes = Buffer.from(source)
    const startToken = "(local.set $out0"
    const lastLane = lane(3)
    const positions = []
    let end = 0
    for (let start = bytes.indexOf(startToken); start !== -1; start = bytes.indexOf(startToken, end)) {
      end = bytes.indexOf(lastLane, start) + lastLane.length
      const preceding = bytes.subarray(0, start).toString().split(/\n/)
      const column = Array.from(preceding.at(-1)).length + 1
      positions.push({ line: preceding.length, column, start, end })
    }
    return positions
  }

  const one = fixture()
  const two = one.slice(0, -1) + "\n" + one.slice(one.indexOf("  (func")).replace("$quad", "$second")
  for (const source of [one, two.replaceAll("\n", "\r\n")]) {
    const ordinary = report(source, ["--strict"])
    assert(!Object.hasOwn(ordinary, "hints"))
    const { hints, ...rest } = report(source, ["--simd-hints", "--strict"])
    assert.deepEqual(rest, ordinary)
    const record = run(source, ["simd-hints", "fixture.watt"])
    assert.equal(record.status, 0, record.err)
    assert.deepEqual(JSON.parse(record.out), hints)
    assert.deepEqual(hints, spans(source).map(span => ({
      code, op: "i32.add", lanes: 4, message, span, file: "fixture.watt",
    })))
    assert.equal(lint(source, "--strict").out, "")
    assert.deepEqual(lint(source, "--simd-hints", "--strict"), {
      status: 0, err: "",
      out: spans(source).map(({ line, column, start, end }) =>
        `fixture.watt:${line}:${column} ${code} ${message} [${start},${end})\n`).join(""),
    })
  }

  const warning = one.replace("local.get $out3))", "local.get $out3 i32.const 0 i32.add))")
  const ordinaryWarning = report(warning, ["--strict"], 1)
  const { hints: warningHints, ...rest } = report(warning, ["--simd-hints", "--strict"], 1)
  assert.deepEqual(rest, ordinaryWarning)
  assert.equal(warningHints.length, 1)
  assert(ordinaryWarning.diagnostics.some(d => d.code === "REDUNDANT_ADD_ZERO"))
  const textWarning = lint(warning, "--simd-hints", "--strict")
  assert.equal(textWarning.status, 1)
  const warningOffset = textWarning.out.indexOf("REDUNDANT_ADD_ZERO")
  assert(warningOffset >= 0 && warningOffset < textWarning.out.indexOf(code))
  const repeatedWarning = warning.replace("i32.const 0 i32.add))", "i32.const 0 i32.add i32.const 0 i32.add))")
  const limited = run(repeatedWarning, ["lint", "fixture.watt", "--simd-hints", "--strict", "--json"], 1)
  assert.equal(limited.status, 1, limited.err)
  const limitedReport = JSON.parse(limited.out)
  assert.equal(limitedReport.omitted, 1)
  assert.equal(limitedReport.diagnostics.length, 1)
  assert.deepEqual(limitedReport.hints, warningHints)

  const rejected = run(one, ["checked-query", "fixture.watt", "type mismatch", "lint", "--json", "--simd-hints"])
  assert.equal(rejected.status, 1, rejected.err)
  const rejectedReport = JSON.parse(rejected.out)
  assert.deepEqual(rejectedReport.hints, [])
  assert(rejectedReport.diagnostics.some(d => d.code === "INVALID_SOURCE"))

  for (const options of [
    ["--style"], ["--external", "missing.wat"], ["--simd-hints"], ["--source-only"], ["--format", "markdown"],
  ]) {
    const result = lint(one, "--simd-hints", ...options)
    assert.equal(result.status, 2, options.join(" "))
    assert.equal(result.out, "")
    assert.match(result.err, /Invalid source tool arguments/)
  }
  const malformed = lint(one.slice(0, -1), "--simd-hints", "--json")
  assert.equal(malformed.status, 2)
  assert.equal(malformed.out, "")
  assert.match(malformed.err, /unclosed parenthesis/)

  for (const [label, source] of [
    ["no function", "(module)"],
    ["type use", fixture({ lead: "(type $t (func))", params: "(type $t) " + sources })],
    ["three lanes", fixture({ body: lanes.slice(1) })],
    ["mixed operator", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.sub")] })],
    ["duplicate destination", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$input3", "$out0")] })],
    ["reads a prior result", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$out0")] })],
    ["unknown name", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "$missing")] })],
    ["numbered alias", fixture({ body: [...lanes.slice(0, 3), lane(3, "i32.add", "4")] })],
    ["quoted declaration", fixture({ params: sources.replace("$input1", '$"input1"') })],
    ["ambiguous binding", fixture({ params: sources + " (param $out1 i32)" })],
    ["different source type", fixture({ params: sources.replace("$input1 i32", "$input1 i64") })],
    ["different destination type", fixture({ locals: results.replace("$out1 i32", "$out1 i64") })],
    ["unnamed alias type", fixture({ lead: "(distinct $input1 i32)" })],
    ["intervening effect", fixture({ body: [lanes[0], "(call $record)", ...lanes.slice(1)] })],
    ["memory operand", fixture({ body: [lanes[0].replace("(local.get $input0)", "(i32.load (local.get $input0))"), ...lanes.slice(1)] })],
    ["control boundary", fixture({ body: [`(block ${lanes.join(" ")})`] })],
    ["flat prefix", fixture({ body: ["nop", ...lanes] })],
  ]) {
    assert.deepEqual(report(source, ["--simd-hints"]).hints, [], label)
  }

  const loadLane = (n, offset, { base = "$ptr", dest = `$out${n}` } = {}) => {
    const immediate = offset === null ? "" : ` offset=${offset}`
    return `(local.set ${dest} (i32.load${immediate} (local.get ${base})))`
  }
  const loadLanes = [4, 8, 12, 16].map((offset, n) => loadLane(n, offset))
  const memory = '(memory $m (export "memory") 1 1)'
  const loadFixture = (lead = memory, body = loadLanes) =>
    fixture({ lead, body, params: "(param $ptr i32) (param $other i32)" })
      .replace("(func $quad ", '(func $load (export "read") ')
  const loadSource = loadFixture()
  const loadMessage = "Four contiguous i32 loads. Consider a 16-byte v128.load with the same base and first offset."
  const loadCode = "SIMD_I32_LOAD_QUAD"
  const firstLoad = Buffer.from(loadSource).indexOf(loadLanes[0])
  const lastLoadEnd = Buffer.from(loadSource).indexOf(loadLanes[3]) + loadLanes[3].length
  const loadPrefix = Buffer.from(loadSource).subarray(0, firstLoad).toString().split("\n")
  const loadSpan = {
    line: loadPrefix.length, column: loadPrefix.at(-1).length + 1, start: firstLoad, end: lastLoadEnd,
  }
  const expectedLoad = {
    code: loadCode, op: "i32.load", lanes: 4, message: loadMessage, span: loadSpan, file: "fixture.watt",
  }
  const loadDefault = report(loadSource, ["--strict"])
  const { hints: loadHints, ...withoutLoadHints } = report(loadSource, ["--simd-hints", "--strict"])
  assert.deepEqual(withoutLoadHints, loadDefault)
  assert.deepEqual(loadHints, [expectedLoad])
  assert.deepEqual(lint(loadSource, "--simd-hints", "--strict"), {
    status: 0, err: "",
    out: `fixture.watt:${loadSpan.line}:${loadSpan.column} ${loadCode} ${loadMessage} [${firstLoad},${lastLoadEnd})\n`,
  })
  const zeroOffset = loadFixture(memory, [null, 4, 8, 12].map((offset, n) => loadLane(n, offset)))
  assert.deepEqual(report(zeroOffset, ["--simd-hints", "--strict"]).hints.map(hint => hint.code), [loadCode])
  const both = one.slice(0, -1) + "\n  " + loadSource.slice("(module ".length)
  assert.deepEqual(report(both, ["--simd-hints", "--strict"]).hints.map(hint => hint.code), [code, loadCode])

  for (const [label, source] of [
    ["no memory", loadFixture("")],
    ["imported memory", loadFixture('(import "host" "memory" (memory 1))')],
    ["inline imported memory", loadFixture('(memory (import "host" "memory") 1)')],
    ["shared memory", loadFixture("(memory 1 1 shared)")],
    ["memory64", loadFixture("(memory i64 1)")],
    ["multiple memories", loadFixture(memory + " (memory 1)")],
    ["overlap", loadFixture(memory, [...loadLanes.slice(0, 3), loadLane(3, 14)])],
    ["gap", loadFixture(memory, [...loadLanes.slice(0, 3), loadLane(3, 20)])],
    ["descending offsets", loadFixture(memory, [...loadLanes].reverse())],
    ["explicit alignment", loadFixture(memory, loadLanes.map(lane => lane.replace(" (local.get", " align=1 (local.get")))],
    ["explicit memory index", loadFixture(memory, loadLanes.map(lane => lane.replace("i32.load ", "i32.load 0 ")))],
    ["different base", loadFixture(memory, [...loadLanes.slice(0, 3), loadLane(3, 16, { base: "$other" })])],
    ["dependent base", loadFixture(memory, [...loadLanes.slice(0, 3), loadLane(3, 16, { base: "$out0" })])],
    ["duplicate local", loadFixture(memory, [...loadLanes.slice(0, 3), loadLane(3, 16, { dest: "$out0" })])],
    ["loop boundary", loadFixture(memory, [`(loop ${loadLanes.join(" ")})`])],
    ["intervening store", loadFixture(memory, [loadLanes[0], "(i32.store (local.get $ptr) (i32.const 5))", ...loadLanes.slice(1)])],
    ["incomplete group", loadFixture(memory, loadLanes.slice(0, 3))],
    ["outside any memory32", loadFixture(memory, [4294967283, 4294967287, 4294967291, 4294967295]
      .map((offset, n) => loadLane(n, offset)))],
  ]) {
    assert.deepEqual(report(source, ["--simd-hints"]).hints, [], label)
  }

  // This separately written vector specimen reads the same bytes. Compare
  // results and the trap boundary against the scalar module at real addresses.
  const vectorLanes = [
    "(local.set $words (v128.load offset=4 align=1 (local.get $ptr)))",
    ...[0, 1, 2, 3].map(n => `(local.set $out${n} (i32x4.extract_lane ${n} (local.get $words)))`),
  ]
  const vectorSource = loadFixture(memory, vectorLanes).replace("(local $out0", "(local $words v128) (local $out0")
  const loadPair = [loadSource, vectorSource].map(source => {
    writeFileSync(wat, source)
    execFileSync(process.env.WAT2WASM || "wat2wasm", [wat, "-o", wasm], { stdio: "inherit" })
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(readFileSync(wasm)))
    const bytes = new Uint8Array(exports.memory.buffer)
    for (let i = 0; i < bytes.length; i++) bytes[i] = i * 19
    return { exports, bytes }
  })
  const view = new DataView(loadPair[0].bytes.buffer)
  for (const address of [0, 1, 0xffff - 19]) {
    const expected = [4, 8, 12, 16].map(offset => view.getInt32(address + offset, true))
    for (const { exports } of loadPair) assert.deepEqual(exports.read(address, 0), expected)
  }
  for (const { exports, bytes } of loadPair) {
    const before = bytes.slice()
    for (const address of [0xffff - 18, -4, -1]) {
      assert.throws(() => exports.read(address, 0), WebAssembly.RuntimeError)
    }
    assert.deepEqual(bytes, before)
  }

  const storeLane = (base, offset, value) =>
    `(i32.store${offset === 0 ? "" : ` offset=${offset}`} (i32.const ${base}) (local.get $${value}))`
  const storeParams = "(param $a i32) (param $b i32) (param $c i32) (param $d i32)"
  const values = ["a", "b", "c", "d"]
  const stores = (base, first = 0) => values.map((value, i) => storeLane(base, first + i * 4, value))
  const storeFixture = (body, limit = "1 1") =>
    `(module (memory (export "memory") ${limit})\n  (func (export "store") ${storeParams}\n    ${body.join("\n    ")}))`
  const storeBody = stores(65520)
  const storeSource = storeFixture(storeBody)
  assert.equal(readFileSync(new URL("../tests/simd-writes.wat.txt", import.meta.url), "utf8"), storeSource + "\n")
  const storeDefault = report(storeSource, ["--strict"])
  const { hints: storeHints, ...withoutStoreHints } = report(storeSource, ["--simd-hints", "--strict"])
  assert.deepEqual(withoutStoreHints, storeDefault)
  const storeBytes = Buffer.from(storeSource)
  const storeStart = storeBytes.indexOf(storeBody[0])
  const storeEnd = storeBytes.indexOf(storeBody[3]) + storeBody[3].length
  const storeCode = "SIMD_I32_STORE_QUAD"
  const storeMessage = "Four contiguous i32 stores fit in initial memory. Consider v128.store with packed lanes."
  assert.deepEqual(storeHints, [{
    code: storeCode, op: "i32.store", lanes: 4, message: storeMessage, file: "fixture.watt",
    span: { line: 3, column: 5, start: storeStart, end: storeEnd },
  }])
  assert.deepEqual(lint(storeSource, "--simd-hints", "--strict"), {
    status: 0, err: "", out: `fixture.watt:3:5 ${storeCode} ${storeMessage} [${storeStart},${storeEnd})\n`,
  })
  const unaligned = storeFixture(stores(3, 2))
  assert.deepEqual(report(unaligned, ["--simd-hints", "--strict"]).hints.map(hint => hint.code), [storeCode])
  const enoughInitial = storeFixture(stores(65521), "2 2")
  assert.deepEqual(report(enoughInitial, ["--simd-hints", "--strict"]).hints.map(hint => hint.code), [storeCode])
  const lastMemory32Bytes = storeFixture(stores(4294967280), "65536 65536")
  assert.deepEqual(report(lastMemory32Bytes, ["--simd-hints", "--strict"]).hints.map(hint => hint.code), [storeCode])
  const partial = storeFixture(stores(65521), "1 2")
  for (const [label, source] of [
    ["insufficient initial span", partial],
    ["zero initial size", storeFixture(stores(0), "0 1")],
    ["overflowing effective address", storeFixture(stores(4294967292, 4))],
    ["overlapping byte ranges", storeFixture([...storeBody.slice(0, 3), storeLane(65520, 10, "d")])],
    ["alias with another base and offset", storeFixture([...storeBody.slice(0, 3), storeLane(65528, 0, "d")])],
    ["gapped ranges", storeFixture([...storeBody.slice(0, 3), storeLane(65520, 16, "d")])],
    ["dynamic address", storeFixture(storeBody.map(lane => lane.replace("(i32.const 65520)", "(local.get $a)")))],
    ["load after a prior store", storeFixture([...storeBody.slice(0, 3),
      storeBody[3].replace("(local.get $d)", "(i32.load (i32.const 65520))")])],
    ["shared writes", storeFixture(storeBody, "1 1 shared")],
    ["between-group write", storeFixture([storeBody[0], storeLane(0, 0, "a"), ...storeBody.slice(1)])],
    ["loop boundary", storeFixture([`(loop ${storeBody.join(" ")})`])],
    ["three stores", storeFixture(storeBody.slice(0, 3))],
  ]) {
    assert.deepEqual(report(source, ["--simd-hints"]).hints, [], label)
  }

  const packed = (base, offset) => `(v128.store offset=${offset} (i32.const ${base})
      (i32x4.replace_lane 3
        (i32x4.replace_lane 2
          (i32x4.replace_lane 1 (i32x4.splat (local.get $a)) (local.get $b))
          (local.get $c))
        (local.get $d)))`
  const instantiateStore = source => {
    writeFileSync(wat, source)
    execFileSync(process.env.WAT2WASM || "wat2wasm", [wat, "-o", wasm], { stdio: "inherit" })
    return new WebAssembly.Instance(new WebAssembly.Module(readFileSync(wasm))).exports
  }
  const inputWords = [0x1234_5678, -1, -0x8000_0000, 0x7fff_ffff]
  const expectedMemory = (address, count) => {
    const expected = new Uint8Array(65536).fill(0x5a)
    const view = new DataView(expected.buffer)
    for (let i = 0; i < count; i++) view.setInt32(address + i * 4, inputWords[i], true)
    return expected
  }
  for (const [source, base, offset] of [[storeSource, 65520, 0], [unaligned, 3, 2]]) {
    for (const specimen of [source, storeFixture([packed(base, offset)])]) {
      const probe = instantiateStore(specimen)
      const bytes = new Uint8Array(probe.memory.buffer).fill(0x5a)
      probe.store(...inputWords)
      assert.deepEqual(bytes, expectedMemory(base + offset, 4))
    }
  }
  // With only 15 bytes left the scalar sequence writes three lanes before
  // trapping. The vector version traps before any write, making this unsafe.
  for (const [specimen, count] of [[partial, 3], [storeFixture([packed(65521, 0)], "1 2"), 0]]) {
    const probe = instantiateStore(specimen)
    const bytes = new Uint8Array(probe.memory.buffer).fill(0x5a)
    assert.throws(() => probe.store(...inputWords), WebAssembly.RuntimeError)
    assert.deepEqual(bytes, expectedMemory(65521, count))
  }

  console.log("SIMD hints preserve lint reports and status, locate independent lanes, and suppress unsupported or rejected groups.")
} finally {
  rmSync(work, { recursive: true, force: true })
}
