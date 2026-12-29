// Exercise the shared source tool directly, without rebuilding Rust or WATTLE.
import assert from "node:assert/strict"
import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { WASI } from "node:wasi"
const tool = new WebAssembly.Module(readFileSync(process.argv[2]))
const original = readFileSync(resolve(import.meta.dirname, "simd-writes.wat.txt"), "utf8")
const source = "case.wat"
const dir = mkdtempSync(join(tmpdir(), "watt-lint-ignore-"))
function execute(input, args, expected = 0, module = tool) {
  writeFileSync(join(dir, source), input)
  const out = openSync(join(dir, "out"), "w")
  const err = openSync(join(dir, "err"), "w")
  try {
    const wasi = new WASI({version: "preview1", args: ["source", ...args], preopens: {"/home": dir}, returnOnExit: true, stdout: out, stderr: err})
    const status = wasi.start(new WebAssembly.Instance(module, wasi.getImportObject()))
    assert.equal(status, expected, String(readFileSync(join(dir, "err"))))
  } finally { closeSync(out); closeSync(err) }
  return String(readFileSync(join(dir, "out")))
}
const review = input => JSON.parse(execute(input, ["simd-review", source]))
const annotate = text => original.replace("    (i32.store (", `    ${text}\n    (i32.store (`)
// Historical tools printed each active hint without its byte range. Derive
// only that suffix from their own JSON and compare every other byte as before.
function baselineOutput(input, args, baseline) {
  let text = execute(input, args, 0, baseline)
  if (args.includes("--simd-hints") && !args.includes("--json")) {
    const { hints } = JSON.parse(execute(input, [...args, "--json"], 0, baseline))
    for (const { file, span, code, message } of hints) {
      const line = `${file}:${span.line}:${span.column} ${code} ${message}`
      const ranged = `${line} [${span.start},${span.end})\n`
      text = text.replace(`${line}\n`, () => ranged)
      assert.ok(text.includes(ranged), line)
    }
  }
  return text
}
try {
  if (process.argv[3]) {
    const baseline = new WebAssembly.Module(readFileSync(process.argv[3]))
    for (const args of [["lint", source, "--json", "--strict"], ["lint", source, "--simd-hints", "--json", "--strict"], ["lint", source, "--simd-hints", "--strict"], ["simd-hints", source], ["fmt", source]]) {
      assert.equal(execute(original, args), baselineOutput(original, args, baseline), args.join(" "))
    }
  }
  const base = review(original)
  assert.equal(base.hints.length, 1)
  assert.deepEqual(base.lint_ignores, [])
  const code = "SIMD_I32_STORE_QUAD"
  const directive = `;; @lint-ignore ${code}: mittaus, λ ja 🚀`
  const annotated = annotate(directive)
  const accepted = review(annotated)
  assert.deepEqual(accepted.hints, [])
  const expectedStart = Buffer.byteLength(annotated.slice(0, annotated.indexOf(";; @lint-ignore")))
  const targetStart = Buffer.byteLength(annotated.slice(0, annotated.indexOf("(i32.store (")))
  assert.deepEqual(accepted.lint_ignores.map(x => [x.code, x.reason, x.status, x.span.start, x.target.start]), [[code, "mittaus, λ ja 🚀", "suppressed", expectedStart, targetStart]])
  assert.deepEqual(accepted.lint_ignores[0].span, {line: 3, column: 5, start: 128, end: 184})
  assert.deepEqual(accepted.lint_ignores[0].target, {line: 4, column: 5, start: 189, end: 408})
  for (const [text, status] of [
    [";; @lint-ignore SIMD_I32_LOAD_QUAD: wrong rule", "unmatched"],
    [";; @lint-ignore SIMD_UNKNOWN: new rule", "unknown"],
    [`;; @lint-ignore ${code}:   `, "malformed"],
    [`;; @lint-ignore ${code}`, "malformed"],
    [`;; @lint-ignore ${code}: stale\n    ;; other comment`, "unmatched"],
  ]) {
    const report = review(annotate(text))
    assert.equal(report.hints.length, 1, text)
    assert.equal(report.lint_ignores[0].status, status, text)
  }
  // Terminal C1/CSI and Unicode bidi controls never appear in audit output,
  // even when embedded after visible text. The whole unsafe reason is dropped.
  for (const control of ["\u0085", "\u009b", "\u061c", "\u200e", "\u200f",
    "\u2028", "\u2029", "\u202a", "\u202b", "\u202c", "\u202d", "\u202e",
    "\u2066", "\u2067", "\u2068", "\u2069", "\u206a", "\u001b", "\u007f"]) {
    for (const reason of [control, `visible${control}prose`]) {
      const input = annotate(`;; @lint-ignore ${code}: ${reason}`)
      const raw = execute(input, ["simd-review", source])
      const report = JSON.parse(raw)
      assert.equal(report.hints.length, 1, JSON.stringify(reason))
      assert.equal(report.lint_ignores[0].status, "malformed", JSON.stringify(reason))
      assert.equal(report.lint_ignores[0].reason, "")
      assert.equal(raw.includes(control), false)
      const textAudit = execute(input, ["lint", source, "--simd-hints", "--strict"])
      assert.equal(textAudit.includes(control), false)
      assert.match(textAudit, /lint-ignore SIMD_I32_STORE_QUAD malformed/)
    }
  }
  for (const reason of ["\u00a0", "\u200b", "\u200c\u200d", "\ufeff", "\ufe0f", "\u2800", "\u3164", "\u{e0100}", "\u{1bca0}", "\u0300\u0301", "\u{13430}", " \u034f\u200b "]) {
    const report = review(annotate(`;; @lint-ignore ${code}: ${reason}`))
    assert.equal(report.hints.length, 1, JSON.stringify(reason))
    assert.equal(report.lint_ignores[0].status, "malformed", JSON.stringify(reason))
    assert.equal(report.lint_ignores[0].reason, "")
  }
  const international = "مقایسه‌پذیر 👩‍💻 ✈️ cafe\u0301"
  const internationalReview = review(annotate(`;; @lint-ignore ${code}: ${international}`))
  assert.deepEqual(internationalReview.hints, [])
  assert.equal(internationalReview.lint_ignores[0].reason, international)
  const badCode = review(annotate(";; @lint-ignore SIMD_I32\u009b_STORE_QUAD: text"))
  assert.equal(badCode.lint_ignores[0].status, "malformed")
  assert.equal(badCode.lint_ignores[0].code, "")
  assert.equal(badCode.hints.length, 1)
  // The direct private parser also rejects malformed UTF-8 safely (the
  // native checked source path rejects it before analysis).
  const badUtf8 = Buffer.from(annotate(`;; @lint-ignore ${code}: badUTF8`))
  const at = badUtf8.indexOf("badUTF8")
  for (const bytes of [[0x80], [0xc0, 0x80], [0xc2], [0xe0, 0x80, 0x80], [0xed, 0xa0, 0x80], [0xf4, 0x90, 0x80, 0x80], [0xc2, 0x41]]) {
    const input = Buffer.concat([badUtf8.subarray(0, at), Buffer.from(bytes), badUtf8.subarray(at + 7)])
    const report = review(input)
    assert.equal(report.hints.length, 1)
    assert.equal(report.lint_ignores[0].status, "malformed")
    assert.equal(report.lint_ignores[0].reason, "")
  }
  const moved = review(original.replace("  (func", `  ${directive}\n  (func`))
  assert.equal(moved.hints.length, 1)
  assert.equal(moved.lint_ignores[0].status, "unmatched")
  const style = JSON.parse(execute(original.replace("  (func", `  ${directive}\n  (func`), ["lint", source, "--style", "--json", "--strict"], 1))
  assert.ok(style.diagnostics.some(x => x.code === "MISSING_DOC"))
  const duplicate = review(annotate(`${directive}\n    ${directive}`))
  assert.equal(duplicate.hints.length, 1)
  assert.deepEqual(duplicate.lint_ignores.map(x => x.status), ["duplicate", "duplicate"])
  const triple = review(annotate(`${directive}\n    ${directive}\n    ${directive}`))
  assert.deepEqual(triple.lint_ignores.map(x => x.status), ["duplicate", "duplicate", "duplicate"])
  assert.equal(triple.hints.length, 1)
  const nested = review(annotate(`(; nested (; ${directive} ;) ;)`))
  assert.equal(nested.hints.length, 1)
  assert.deepEqual(nested.lint_ignores, [])
  const stringLookalike = review(original.replace("  (func", `  (data (i32.const 0) \"${directive}\")\n  (func`))
  assert.equal(stringLookalike.hints.length, 1)
  assert.deepEqual(stringLookalike.lint_ignores, [])
  const load = readFileSync(resolve(import.meta.dirname, "simd-reads.wat.txt"), "utf8")
    .replace("(; μ ;) (local.set", ";; @lint-ignore SIMD_I32_LOAD_QUAD: address experiment\n    (local.set")
  const add = `(module (func (param $v i32)
    (local $a i32) (local $b i32) (local $c i32) (local $d i32)
    ;; @lint-ignore SIMD_I32_QUAD: packing measured slower
    (local.set $a (i32.add (local.get $v) (local.get $v)))
    (local.set $b (i32.add (local.get $v) (local.get $v)))
    (local.set $c (i32.add (local.get $v) (local.get $v)))
    (local.set $d (i32.add (local.get $v) (local.get $v)))))`
  for (const [input, rule] of [[load, "SIMD_I32_LOAD_QUAD"], [add, "SIMD_I32_QUAD"]]) {
    const result = review(input)
    assert.deepEqual(result.hints, [])
    assert.equal(result.lint_ignores[0].code, rule)
    assert.equal(result.lint_ignores[0].status, "suppressed")
  }
  const bytes = readFileSync(resolve(import.meta.dirname, "simd-byte-equal.wat.txt"), "utf8")
  const endianRoot = resolve(import.meta.dirname, "../experiments/simd-endian-hint")
  const endian = readFileSync(join(endianRoot, "positive.wat"), "utf8")
  const byteCode = "SIMD_BYTE_EQUAL"
  const endianCode = "SIMD_ENDIAN32_BLOCK"
  const markBytes = (input, rule = byteCode) => input.replace("    (; θ ;) (loop $more", `    (; θ ;)\n    ;; @lint-ignore ${rule}: λ packing cost\n    (loop $more`)
  const markEndian = (input, rule = endianCode) => input.replace("    (loop $words", `    ;; @lint-ignore ${rule}: λ partial-write risk\n    (loop $words`)
  const assertLoopSuppressed = (input, code, anchor, endMarker) => {
    // Same byte lengths, same original code and trivia positions, but the
    // lookalike comment is not a directive: it produces the active span.
    const active = review(input.replace("@lint-ignore", "@lint-offset"))
    assert.equal(active.hints.length, 1, code)
    assert.equal(active.hints[0].code, code)
    const suppressed = review(input)
    assert.deepEqual(suppressed.hints, [], code)
    assert.equal(suppressed.lint_ignores[0].status, "suppressed")
    assert.equal(suppressed.lint_ignores[0].code, code)
    const target = suppressed.lint_ignores[0].target
    assert.deepEqual(target, active.hints[0].span)
    assert.equal(target.start, Buffer.byteLength(input.slice(0, input.indexOf(anchor))))
    assert.equal(target.end, Buffer.byteLength(input.slice(0, input.indexOf(endMarker))))
    return target
  }
  for (const [input, rule] of [[bytes, byteCode], [endian, endianCode]]) {
    const result = review(input)
    assert.equal(result.hints.length, 1)
    assert.equal(result.hints[0].code, rule)
    assert.deepEqual(result.lint_ignores, [])
    if (process.argv[3]) {
      const baseline = new WebAssembly.Module(readFileSync(process.argv[3]))
      assert.equal(execute(input, ["lint", source, "--json", "--strict"]), execute(input, ["lint", source, "--json", "--strict"], 0, baseline))
      const plain = JSON.parse(execute(input, ["lint", source, "--simd-hints", "--json", "--strict"], 0, baseline))
      const hinted = JSON.parse(execute(input, ["lint", source, "--simd-hints", "--json", "--strict"]))
      assert.deepEqual(hinted.hints.map(x => x.code), [rule])
      delete plain.hints
      delete hinted.hints
      assert.deepEqual(hinted, plain)
      const oldText = execute(input, ["lint", source, "--simd-hints", "--strict"], 0, baseline)
      const newText = execute(input, ["lint", source, "--simd-hints", "--strict"])
      assert.equal(newText.split("\n").filter(line => !line.includes(` ${rule} `)).join("\n"), oldText)
    }
  }
  const byteSpan = assertLoopSuppressed(markBytes(bytes).replaceAll("\n", "\r\n"), byteCode, "(loop $more", "\r\n    i32.const 1")
  const endianSpan = assertLoopSuppressed(markEndian(endian), endianCode, "(loop $words", "\n    local.get $i")
  assertLoopSuppressed(markEndian(endian).replaceAll("\n", "\r\n"), endianCode, "(loop $words", "\r\n    local.get $i")
  const compiler = readFileSync(resolve(import.meta.dirname, "../bootstrap/compiler.watt"), "utf8")
  const start = compiler.indexOf("  (func $equal ")
  const end = compiler.indexOf("\n\n", start)
  const block = `(module (memory 1) ${compiler.slice(start, end)})`
  assert.equal(review(block).hints[0].code, byteCode)
  const blockAnnotated = block.replace("(block $done", `;; @lint-ignore ${byteCode}: guarded path measured slower\n    (block $done`)
  assert.deepEqual(review(blockAnnotated).lint_ignores[0].target, review(blockAnnotated.replace("@lint-ignore", "@lint-offset")).hints[0].span)
  assert.equal(review(block.replaceAll("$done", "$more")).hints.length, 0)
  // Distinct pattern controls: mismatched index/offset, imported-source
  // helper, misbound induction, wrong endian masks, effects and bounds.
  for (const negative of [bytes.replace("(local.get $b) (local.get $n)", "(local.get $b) (local.get $a)"), bytes.replaceAll("i32.ne", "i32.eq"), bytes.replaceAll("i32.load8_u", "i32.load8_u offset=1"), bytes.replace("(memory 1)", "(memory 1) (memory 1)")]) assert.deepEqual(review(negative).hints, [])
  for (const name of ["negative-import-source.wat", "invalid-duplicate-local.wat", "negative-destination-oob.wat", "negative-extra-effect.wat", "negative-helper-effect.wat", "negative-helper-numeric-call.wat", "negative-helper-wrong-mask.wat", "negative-hidden-helper-effect.wat", "negative-imported-helper.wat", "negative-induction-not-zero.wat", "negative-partial-write-trap.wat", "negative-quoted-helper.wat", "negative-quoted-local.wat", "negative-source-local.wat", "negative-stride-eight.wat", "negative-two-memories.wat", "negative-wrong-index.wat"]) {
    assert.deepEqual(review(readFileSync(join(endianRoot, name), "utf8")).hints, [], name)
  }
  for (const name of ["positive-decimal-mask.wat", "positive-relocated.wat", "positive-same-label-as-local.wat"]) assert.equal(review(readFileSync(join(endianRoot, name), "utf8")).hints[0].code, endianCode, name)
  const mixed = (a, b) => a.trimEnd().slice(0, -1) + "\n" + b.split("  (memory 1)\n")[1]
  assert.deepEqual(review(mixed(bytes, endian)).hints.map(x => x.code), [byteCode, endianCode])
  for (const [input, remaining, suppressed] of [[mixed(markBytes(bytes), endian), endianCode, byteCode], [mixed(bytes, markEndian(endian)), byteCode, endianCode]]) {
    const result = review(input)
    assert.deepEqual(result.hints.map(x => x.code), [remaining])
    assert.deepEqual(result.lint_ignores.map(x => [x.code, x.status]), [[suppressed, "suppressed"]])
  }
  for (const [input, active] of [[markBytes(bytes, endianCode), byteCode], [markEndian(endian, byteCode), endianCode]]) {
    const result = review(input)
    assert.deepEqual(result.hints.map(x => x.code), [active])
    assert.equal(result.lint_ignores[0].status, "unmatched")
  }
  console.log("PASS integrated exact suppressed spans", JSON.stringify({byteSpan, endianSpan}))
  const twoSites = annotated.trimEnd().slice(0, -1) + "\n  (func" + original.split("(func")[1].replace('"store"', '"store2"')
  const oneOnly = review(twoSites)
  assert.equal(oneOnly.hints.length, 1)
  assert.equal(oneOnly.lint_ignores.length, 1)
  assert.equal(oneOnly.lint_ignores[0].status, "suppressed")
  const warning = `(module (func (result i32)
    ;; @lint-ignore REDUNDANT_ADD_ZERO: not on the advisory allowlist
    i32.const 1 i32.const 0 i32.add))`
  const warningReport = JSON.parse(execute(warning, ["lint", source, "--simd-hints", "--json", "--strict"], 1))
  assert.equal(warningReport.diagnostics[0].code, "REDUNDANT_ADD_ZERO")
  assert.equal(warningReport.lint_ignores[0].status, "unknown")
  const crlf = review(annotated.replaceAll("\n", "\r\n"))
  assert.deepEqual(crlf.hints, [])
  assert.equal(crlf.lint_ignores[0].status, "suppressed")
  const formatted = execute(annotated, ["fmt", source])
  assert.equal(review(formatted).lint_ignores[0].status, "suppressed")
  assert.deepEqual(review(formatted).hints, [])
  // Public guest lint has the same audit list, and no hints metadata when disabled.
  const json = JSON.parse(execute(annotated, ["lint", source, "--simd-hints", "--json", "--strict"]))
  assert.deepEqual(json.hints, [])
  assert.deepEqual(json.lint_ignores, accepted.lint_ignores)
  const untouched = JSON.parse(execute(original, ["lint", source, "--simd-hints", "--json", "--strict"]))
  assert.equal("lint_ignores" in untouched, false)
  const ordinary = JSON.parse(execute(annotated, ["lint", source, "--json", "--strict"]))
  assert.equal("hints" in ordinary, false)
  assert.equal("lint_ignores" in ordinary, false)
  const text = execute(annotated, ["lint", source, "--simd-hints", "--strict"])
  assert.match(text, /lint-ignore SIMD_I32_STORE_QUAD suppressed mittaus, λ ja 🚀 target case.wat:/)
  const nativeBaseline = process.argv[4] ? new WebAssembly.Module(readFileSync(process.argv[4])) : undefined
  const wides = readFileSync(resolve(import.meta.dirname, "simd-lanes.wat.txt"), "utf8")
  const narrow = (bits, count, width) => `(module (memory 1 1)\n  (func (param $a i32) (param $b i32)\n    (; λ ;) ${Array.from({length:count}, (_,lane)=>`(i32.store${bits} offset=${lane*width} (i32.const 65520) (local.get ${lane%2===0?"$a":"$b"}))`).join("\r\n    ")}\n    (nop)))`
  const array = `(module (memory 1 1)
  (func (result i32) (local $p i32)
    (local.set $p (i32.const 16))
    (; λ ;) (loop $again
      (i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const -3)))
      (local.set $p (i32.add (local.get $p) (i32.const 4)))
      (br_if $again (i32.lt_u (local.get $p) (i32.const 64))))
    local.get $p))`
  const nativeCases = [[wides,["SIMD_I64_PAIR","SIMD_F32_QUAD","SIMD_F64_PAIR"]], [narrow(8,16,1),["SIMD_I8_STORE_GROUP"]], [narrow(16,8,2),["SIMD_I16_STORE_GROUP"]], [array,["SIMD_I32_ARRAY_ADD"]]]
  for(const [input,codes] of nativeCases) {
    if (nativeBaseline) for (const args of [["lint",source,"--json","--strict"],["lint",source,"--simd-hints","--json","--strict"],["lint",source,"--simd-hints","--strict"],["simd-hints",source]]) assert.equal(execute(input,args),baselineOutput(input,args,nativeBaseline),codes.join(",")+args.join(" "))
    const active=review(input)
    assert.deepEqual(active.hints.map(x=>x.code),codes)
    for(const hint of active.hints) {
      const bytes=Buffer.from(input); const at=hint.span.start;const annotation=`;; @lint-ignore ${hint.code}: verified λ\n    `;
      const annotated=Buffer.concat([bytes.subarray(0,at),Buffer.from(annotation),bytes.subarray(at)]).toString();
      const sameLength=annotated.replace("@lint-ignore","@lint-offset"); const expected=review(sameLength).hints.find(x=>x.code===hint.code);
      const suppressed=review(annotated);assert.deepEqual(suppressed.hints.map(x=>x.code),codes.filter(x=>x!==hint.code));assert.equal(suppressed.lint_ignores[0].status,"suppressed");assert.equal(suppressed.lint_ignores[0].code,hint.code);assert.deepEqual(suppressed.lint_ignores[0].target,expected.span);
      console.log("PASS native active/suppressed",hint.code,JSON.stringify(expected.span))
    }
  }
  assert.deepEqual(review(array.replace("i32.lt_u", "i32.lt_s")).hints,[])
  console.log("PASS shared lint suppression: active/suppressed, stale/unknown/malformed/duplicate, nested comments, CRLF/UTF-8, formatting, strict opt-in and JSON/text audit")
} finally { rmSync(dir, {recursive: true, force: true}) }
