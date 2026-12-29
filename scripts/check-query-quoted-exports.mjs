// WATT=... node scripts/check-query-quoted-exports.mjs shell.wasm source.wasm compiler.wasm
import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { defaultHostEnv } from "./default-host-env.mjs"

const cli = resolve(process.env.WATT || join(import.meta.dirname, "../target/debug/watt"))
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"]
assert.equal(process.argv.length, 5, "Supply the shell, source and compiler modules")
const dir = mkdtempSync(join(tmpdir(), "watt-quoted-exports-"))
const read = file => readFileSync(join(dir, file))
const utf8 = new TextDecoder("utf-8", { fatal: true })
function run(args, input, status = 0) {
  const result = spawnSync(cli, args, { cwd: dir, env: defaultHostEnv, input, timeout: 60000 })
  if (result.error) throw result.error
  assert.equal(result.status, status, `${args.join(" ")}\n${result.stderr}`)
  if (status === 2) {
    assert.ok(result.stderr.length)
    assert.equal(result.stdout.length, 0, "Rejected names must not leak a partial snapshot")
  }
  return result.stdout
}

// Identifier spelling can change at the use site. Keep the third reference
// unchanged to detect accidental reassignment by ordinal or prefix.
const lines = [
  "(module",
  "  ;; Speed in m/s 🛰️",
  '  (func $speed (result i32) (i32.const 5))',
  '  (export "velocity" (func $"speed"))',
  "  ;; Range in metres.",
  '  (func $"range" (result i32) (i32.const 7))',
  '  (export "distance" (func $range))',
  "  ;; Independent calibration.",
  '  (func $speed2 (result i32) (i32.const 9))',
  '  (export "control" (func $speed2))',
  "  ;; Measure the radius.",
  '  (; yö 🚀 ;) (func $"säde" (result i32) (i32.const 11))',
  '  (export "radius" (func $"s\\c3\\a4\\u{64}e")))',
  "",
]
const source = Buffer.from(lines.join("\r\n"))
const missing = Buffer.from(source.toString().replace('$"speed"', '$"speed3"'))
const expected = [["velocity", 5], ["distance", 7], ["control", 9], ["radius", 11]]
const guest = ["run", "--shell", "--disk", "qa.disk", "watt.wasm", "--"]
// A type use supplies unnamed slots. Index zero is deliberately incompatible.
const signatures = [
  "(module",
  "  (type $Other (func (param i64) (result i64)))",
  '  (type $"Step" (func (param i32) (result i32)))',
  "  (type $Plain (func (param i32) (result i32)))",
  ...["$Step", '$"St\\65p"', '$"Plain"', "1"].flatMap((id, i) => [
    "  ;; @returns {i32} Value.",
    "  (func $step" + i + " (type " + id + ") (local.get 0))",
  ]),
  ")", "",
].join("\r\n")

// A scalar type starts a group of unnamed slots. An ordinary function type
// and a near match to a scalar name must still allow a named parameter.
const scalarSlots = [
  "(module",
  "  (type $Age (func (param i32)))",
  "  (alias $Count i32)",
  '  (distinct $"T\\69me" i32)',
  '  (func $a (export "a") (param $"Co\\75nt" i32) (result i32) local.get 1)',
  '  (func $b (export "b") (param $Time i32) (result i32) local.get 1)',
  '  ;; @param {i32} $"A\\67e" Years.',
  '  (func $c (export "c") (param $"Age" i32) (result i32) local.get 0)',
  '  ;; @param {i32} $"T\\69mers" Count.',
  '  (func $d (export "d") (param $Timers i32) (result i32) local.get 0))',
  "",
].join("\r\n")

function checkScalarSlots(report, exports) {
  assert.deepEqual(report.diagnostics, [])
  assert.deepEqual(report.symbols.map(s => [s.name, s.params]), [
    ["a", [["", '$"Co\\75nt"'], ["", "i32"]]],
    ["b", [["", "$Time"], ["", "i32"]]],
    ["c", [['"Age"', "i32"]]],
    ["d", [["Timers", "i32"]]],
  ])
  for (const { name, params } of report.symbols) {
    assert.equal(exports[name].length, params.length)
    assert.equal(exports[name](42, 71), params.length === 2 ? 71 : 42)
  }
}

// A type-only import takes a type index in declaration order, but adds no function.
const importedTypes = [
  "(module",
  "  ;; Types π 🍊",
  '  (import-source "copy.watt" "identity" (type $Copy (func (param i32) (result i32))))',
  "  (type $Other (func (result i64)))",
  "  ;; @returns {i32} Copy.",
  "  (func $indexed (type 0) local.get 0)",
  "  ;; @returns {i32} Copy.",
  "  (func $named (type $Copy) local.get 0)",
  "  ;; @returns {i64} Marker.",
  "  (func $marker (type 1) i64.const 77)",
  "  ;; @returns {i64} Deliberately wrong.",
  "  (func $wrong (type 0) local.get 0))",
  "",
].join("\r\n")

function checkImportedTypes(report) {
  const identity = [[["", "i32"]], ["i32"]]
  assert.deepEqual(report.symbols.map(s => [s.name, s.params, s.results]), [
    ["indexed", ...identity], ["named", ...identity], ["marker", [], ["i64"]], ["wrong", ...identity],
  ])
  const start = Buffer.byteLength(importedTypes.slice(0, importedTypes.lastIndexOf("@returns")))
  assert.deepEqual(report.diagnostics.map(d => [d.code, d.span]), [
    ["DOC_RETURN_TYPE", { line: 11, column: 6, start, end: start + 8 }],
  ])
}

function checkSignatures(report, incorrect) {
  assert.equal(report.symbols.length, 4)
  for (const symbol of report.symbols) {
    assert.deepEqual(symbol.params, [["", "i32"]], symbol.name)
    assert.deepEqual(symbol.results, ["i32"], symbol.name)
  }
  assert.deepEqual(report.diagnostics.map(d => d.code), incorrect ? ["DOC_RETURN_TYPE"] : [])
  if (incorrect) assert.equal(report.diagnostics[0].span.line, 5)
}

// Flat instruction type uses are siblings of the function's declarations.
// Counting a block parameter would move the first local away from index zero.
const controlsSource = [
  "(module",
  "  (type $T (func (param i32) (result i32)))",
  "  (table 1 funcref)",
  "  ;; @returns {i32} A value.",
  '  (func $flat (export "value") (result i32) block (result i32) i32.const 7 end)',
  "  (func $folded (result i32) (block (result i32) (i32.const 7)))",
  "  (func $slot (result i32) (local $v i32) local.get 0 block (param i32) (result i32) end)",
  "  (func $via (type $T) loop (result i32) local.get 0 end)",
  "  (func $empty i32.const 5 block (type $T) end drop)",
  "  (func $indirect i32.const 1 i32.const 0 call_indirect (type $T) drop))",
  "",
].join("\r\n")
function checkControlTypes(report) {
  assert.deepEqual(report.symbols.map(s => [s.name, s.params, s.results]), [
    ["flat", [], ["i32"]], ["folded", [], ["i32"]], ["slot", [], ["i32"]],
    ["via", [["", "i32"]], ["i32"]], ["empty", [], []], ["indirect", [], []],
  ])
  assert.deepEqual(report.diagnostics, [])
}

// $Aa and $B@ share a local-name bucket. Check the full decoded name
// even on a collision. A numeric operand still counts the parameter.
const locals = [
  "(module",
  "  (func (param i32) (result i32)",
  "    (local $Aa i32)",
  "    (local $B@ i32)",
  '    (local $"set" i32)',
  '    (local $"té" i32)',
  "    (local $indexed i32)",
  "    (local.set $set (local.get 5))",
  '    (i32.add (local.get $"A\\61") (local.tee $"t\\c3\\a9" (i32.const 3)))))',
].join("\r\n")
function checkLocals(report) {
  const start = Buffer.from(locals).indexOf("$B@")
  assert.deepEqual(report.diagnostics.map(d => d.code), ["UNUSED_LOCAL"])
  assert.deepEqual(report.diagnostics[0].span, { line: 4, column: 12, start, end: start + 3 })
}

// Compare equivalent @param spellings, keeping the declaration and doc text verbatim.
// A literal $cost parameter (declared as $$cost) wins over removing a leading $.
const documented = [
  "(module",
  "  ;; @param\0@return Price in €.",
  "  ;; @param {i32} cost Fee.",
  '  (func $quoted (param $"co\\73t" i32))',
  '  ;; @param {i32} $"co\\73t" Fee.',
  "  (func $plain (param $cost i32))",
  "  ;; @param {i64} $cost Literal.",
  "  (func $exact (param $cost i32) (param $$cost i64))",
  "  ;; @param {i32} $cost Fee.",
  '  (func $prefixed (param $"cost" i32))',
  '  ;; @param {i32} $"net fee" Amount in €.',
  '  (func $space (param $"net fee" i32))',
  '  ;; @param {i32} "a\\" b" Quoted.',
  '  (func $escape (param $"a\\22\\20b" i32)))',
].join("\r\n")
const incorrect = documented.replace("{i32} cost", "{i64} cost").replace("$cost Fee.", "$count Fee.")
  .replace('{i32} $"net fee"', '{i64} $"net fee"').replace(' b" Quoted.', ' c" Quoted.')
function checkParams(report, wrong) {
  // These tags are adjacent in the guest vocabulary. An embedded zero in
  // the source must not let one keyword match across its terminator.
  const prose = report.symbols[0].fields[0]
  assert.equal(prose.id, "quoted/doc/description/0")
  assert.equal(prose.value, "@param\0@return Price in €.")
  assert.deepEqual(report.symbols.map(s => s.params.map(([name]) => name)),
    [['"co\\73t"'], ["cost"], ["cost", "$cost"], ['"cost"'], ['"net fee"'], ['"a\\22\\20b"']])
  const values = ["Fee.", "Fee.", "Literal.", "Fee.", "Amount in €.", "Quoted."]
  assert.deepEqual(report.symbols.map(s => s.fields.at(-1).value), values)
  const raw = Buffer.from(wrong ? incorrect : documented)
  for (const symbol of report.symbols.slice(-2)) {
    const { span, value } = symbol.fields.at(-1)
    assert.equal(raw.subarray(span.start, span.end).toString(), value)
  }
  const failures = wrong ? [
    ["DOC_PARAM_TYPE", "cost", 3], ["UNKNOWN_DOC_PARAM", "$count", 9],
    ["DOC_PARAM_TYPE", '$"net fee"', 11], ["UNKNOWN_DOC_PARAM", '"a\\" c"', 13],
  ] : []
  assert.deepEqual(report.diagnostics.map(d => d.code), failures.map(([code]) => code))
  failures.forEach(([, word, line], i) => {
    const start = Buffer.from(incorrect).indexOf(word)
    assert.deepEqual(report.diagnostics[i].span, { line, column: 19, start, end: start + word.length })
  })
}

// These functions compute (x - y) * 3. Only "other" subtracts y from itself.
// Keep a plain peer so a missed binding shrinks an existing group.
const copies = {}
for (const [name, x, slot] of [
  ["plain", "$x", "$j"], ["peer", "0", "2"], ["param", '$"x"', "$j"],
  ["local", "$x", '$"\\6a"'], ["other", '$"y"', "$j"],
]) {
  copies[name + ".wat"] = [
    "(module",
    '  (func $' + name + ' (param $x i32) (param $y i32) (result i32)',
    "    (local $j i32)",
    "    (local.set " + slot + " (i32.sub (local.get " + x + ") (local.get $y)))",
    "    (i32.mul (local.get " + slot + ") (i32.const 3))))",
  ].join("\r\n")
}
// Shadowing is resolved by the nearest decoded label. Branching to depth
// one skips the write, so it cannot be an exact copy of depth zero.
const branches = [
  ["shadow", '$"x"', "$x"], ["escape", '$"\\78"', "$x"],
  ["same", "$x", "$x"], ["inner", "$y", "0"], ["outer", "$y", "1"],
]
// Folded conditions run before the if label enters scope. Inside the
// condition's block, $mid is depth 1 and the enclosing $x is depth 2.
// In either arm the new $x shadows the outer $x and has depth 0.
const controls = [
  ...branches.map(([name, label, target]) => [
    name, "(block " + label + " (br_if " + target + " (local.get $v)))", 7, name === "outer" ? 0 : 7,
  ]),
  ...[["mid", "$mid", 7], ["one", "1", 7], ["exit", "$x", 0], ["two", "2", 0]].map(([name, target, result]) => [
    name, "(block $mid (if $x (block (result i32) (br_if " + target + " (local.get $v)) (i32.const 0)) (then nop)))",
    7, result,
  ]),
  ...[["arm", "$x", 7], ["zero", "0", 7], ["skip", "1", 0]].map(([name, target, result]) => [
    name, "(if $x (local.get $v) (then (br " + target + ")) (else (br " + target + ")))",
    result, result,
  ]),
]
copies["branches.wat"] = [
  "(module",
  ...controls.flatMap(([name, body]) => [
    '  (func $' + name + ' (export "' + name + '") (param $v i32) (result i32)',
    "    (local $answer i32)",
    "    (block $x",
    "      " + body,
    "      (local.set $answer (i32.const 7)))",
    "    (local.get $answer))",
  ]),
  ")",
].join("\r\n")

function checkCopies(report) {
  const members = unit => report.groups.filter(g => g.unit === unit && g.kind === "exact")
    .map(g => g.occurrences.map(o => o.symbol).sort()).sort()
  const blocks = [
    ["$escape", "$inner", "$same", "$shadow"],
    ["$mid", "$one"], ["$exit", "$two"], ["$arm", "$zero"],
  ]
  assert.deepEqual(members("function"), [...blocks, ["$local", "$param", "$peer", "$plain"]].sort())
  assert.deepEqual(members("block"), blocks.sort())
}

// These parameters occupy different slots. A tag naming $cost literally
// refers to $$cost here, while the escaped spelling below denotes $cost.
const prices = [
  "(module $prices",
  "  ;; Price in € 🌍.",
  "  ;; @param {i32} cost Euros.",
  "  ;; @param {i64} $cost Literal.",
  '  (func $pay (export "price") (param $cost i32) (param $$cost i64) (result i32) local.get 0))',
  "",
].join("\r\n")
const stub = [
  "(module $prices",
  '  ;; @param {i32} $"co\\73t" Euros.',
  '  ;; @param {i64} $"$cost" Literal.',
  "  (func $price (param $cost i32) (param $$cost i64) (result i32)))",
  "",
].join("\r\n")
const conflicting = stub.replace("Euros.", "Cents.")

function checkExternal(report, file, status) {
  const fields = report.symbols[0].fields.filter(f => f.id.includes("/doc/param/"))
  assert.deepEqual(fields.map(f => [f.id, f.value, f.ty]), [
    ["pay/doc/param/cost", "Euros.", "i32"], ["pay/doc/param/$cost", "Literal.", "i64"],
  ])
  assert.deepEqual(report.diagnostics.map(d => d.code), status ? ["DOC_CONFLICT"] : [])
  if (status) {
    const original = Buffer.from(prices).indexOf("Euros.")
    const next = Buffer.from(conflicting).indexOf("Cents.")
    const [diagnostic] = report.diagnostics
    assert.equal(diagnostic.file, file)
    assert.deepEqual(diagnostic.span, { line: 2, column: 29, start: next, end: next + 6 })
    assert.deepEqual(diagnostic.related, ["prices.wat", { line: 3, column: 24, start: original, end: original + 6 }])
  }
}

// The parser already removed the identifier prefix from $$tax. Its second
// dollar belongs to the name. An export named "$tax" is also a candidate.
const plain = '(func $tax (export "plain") (result i32) i32.const 5)'
const literal = '(func $$tax (export "literal") (result i32) i32.const 7)'
const alias = plain.replace('"plain"', '"$tax"')
const dollars = {
  "tax-doc.wat": "(module $prices\r\n  ;; Amount for the literal dollar.\r\n  (func $$tax (result i32)))\r\n",
  "tax-missing.wat": `(module $prices ${plain})`,
  "tax-both.wat": `(module $prices ${plain} ${literal})`,
  "tax-alias.wat": `(module $prices ${alias})`,
  "tax-ambiguous.wat": `(module $prices ${alias} ${literal})`,
}

function checkDollar(doc) {
  for (const file of ["tax-missing.wat", "tax-ambiguous.wat"]) doc(file, "tax-doc.wat", 2)
  for (const [file, name] of [["tax-both.wat", "$tax"], ["tax-alias.wat", "tax"]]) {
    doc(file, "tax-doc.wat", 0, report => {
      const fields = report.symbols.flatMap(s => s.fields.filter(f => f.kind === "doc")
        .map(f => [s.name, f.file, f.value]))
      assert.deepEqual(fields, [[name, "tax-doc.wat", "Amount for the literal dollar."]])
    })
  }
}

// The quotes in $"copy" delimit an identifier. A literal quote in an
// export name is data, even when its spelling resembles a quoted identifier.
const implementation = '(module $m (func $copy (export "intended") (result i32) i32.const 5) ' +
  '(func $decoy (export "\\22copy\\22") (result i32) i32.const 9))'
const describe = name => [
  "(module $m",
  "  ;; Return the amount.",
  "  (func " + name + " (result i32)))",
  "",
].join("\r\n")
// The first function's display ID is #0. Only an explicit export of
// that name should compete with the named second function.
function ordinalTarget(name, exported = false) {
  const first = exported ? '(export "#0") ' : ""
  return '(module $m (func ' + first + '(result i32) i32.const 5) ' +
    '(func ' + name + ' (export "actual") (result i32) i32.const 7))'
}
const functionDocs = {
  "ordinal-doc.wat": describe('$"#0"'),
  "ordinal-named.wat": ordinalTarget('$"\\230"'),
  "ordinal-only.wat": ordinalTarget("$other"),
  "ordinal-export.wat": ordinalTarget("$other", true),
  "ordinal-both.wat": ordinalTarget('$"#0"', true),
  "missing-name.wat": describe(""),
  "real-name.wat": '(module $m (func $#0 (result i32) i32.const 5))',
  // The stub's second function has display ID read#1 but exports read.
  "collision.wat": '(module $m (func $read (export "value") (result i32) i32.const 5) ' +
    '(func $read#1 (export "decoy") (result i32) i32.const 9))',
  "alias-doc.wat": '(module $m (func $read (result i32))\r\n  ;; Return the amount.\r\n' +
    '  (func (result i32)) (export "r\\65ad" (func 1)))',
  "empty-export.wat": '(module $m (func (export "") (result i32) i32.const 5))',
  "empty-doc.wat": describe('(export "")'),
  "amount.wat": implementation,
  "renamed.wat": implementation.replace("$copy", '$"co\\70y"'),
  "anonymous.wat": implementation.replace("$decoy ", ""),
  "zero.wat": implementation.replace("$copy", '$"co\\00py"').replace("$decoy", "$co"),
  "unrelated.wat": implementation.replace("$copy", "$other"),
  "ambiguous.wat": implementation.replace("\\22copy\\22", "copy"),
  "bare-doc.wat": describe("$copy"),
  "quoted-doc.wat": describe('$"copy"'),
  "escaped-doc.wat": describe('$"co\\70y"'),
  "literal-doc.wat": describe('$"\\22copy\\22"'),
  "zero-doc.wat": describe('$"co\\u{0}py"').replace("$m", '$"\\6d"'),
}

function checkFunctionDocs(prefix, doc) {
  for (const [file, stub, target] of [
    ["amount.wat", "quoted-doc.wat", "intended"],
    ["amount.wat", "escaped-doc.wat", "intended"],
    ["renamed.wat", "bare-doc.wat", "intended"],
    ["amount.wat", "literal-doc.wat", '"copy"'],
    ["anonymous.wat", "quoted-doc.wat", "intended"],
    ["zero.wat", "zero-doc.wat", "intended"],
    ["ordinal-named.wat", "ordinal-doc.wat", "actual"],
    ["ordinal-export.wat", "ordinal-doc.wat", "#0"],
    ["collision.wat", "alias-doc.wat", "value"],
    ["empty-export.wat", "empty-doc.wat", ""],
  ]) {
    doc(file, stub, 0, report => {
      const docs = report.symbols.flatMap(s => s.fields.filter(f => f.kind === "doc")
        .map(f => [s.exports, f.file, f.value]))
      assert.deepEqual(docs, [[[target], stub, "Return the amount."]], file + " " + stub)
    })
  }
  for (const file of ["unrelated.wat", "ambiguous.wat"]) doc(file, "quoted-doc.wat", 2)
  for (const file of ["ordinal-only.wat", "ordinal-both.wat"]) doc(file, "ordinal-doc.wat", 2)
  doc("real-name.wat", "missing-name.wat", 2)
  const query = run([...prefix, "query", "ordinal-only.wat", "--symbol", "#0"])
  const symbols = JSON.parse(utf8.decode(query)).symbols
  assert.deepEqual(symbols.map(s => [s.name, s.exports]), [["#0", []]])
}

// Compare the parameter names by slot. Both scalar types are i32, so a
// type-only check would accept a swap. Keep source spellings in the report.
function declaration(first, second, type = "i32") {
  return [
    "(module $invoice",
    "  ;; Payment in cents.",
    "  (func $pay (param " + first + " i32) (param " + second + " " + type + ") (result i32)))",
  ].join("\r\n")
}

// Compare the type identifiers in order. All three use i32 for storage,
// and the distinct type $i32 shares its spelling with the primitive.
const escapedAge = '$"A\\67e"'
const escapedCode = '$"i\\33\\32"'

// The closing brace of a Unicode escape belongs to the quoted identifier.
// Compare type identities in both directions but keep the author's spelling.
const unicodeAge = '$"A\\u{67}e"'
const taggedTypes = [
  "(module",
  "  (distinct $Age i32) (distinct $Other i32) (distinct $i32 i32)",
  "  ;; @param {" + unicodeAge + "} v Åge.",
  "  ;; @returns {" + unicodeAge + " " + escapedCode + "} Pair.",
  "  (func $pair (param $v $Age) (param $w $i32) (result $Age $i32) local.get $v local.get $w)",
  "  ;; @param {$Age} v Years.",
  "  ;; @returns {$Age} Copy.",
  "  (func $copy (param $v " + escapedAge + ") (result " + escapedAge + ") local.get $v)",
  "  ;; @param {$Other} v Wrong name.",
  "  ;; @returns {i32} Wrong result.",
  "  (func $wrong (param $v $Age) (result $Age) local.get $v)",
  "  ;; @param {i32} v Primitive.",
  "  ;; @returns {$Age $i32} Wrong order.",
  "  (func $reverse (param $v $i32) (param $w $Age) (result $i32 $Age) local.get $v local.get $w)",
  '  (distinct $"Age }\\00a" i32)',
  '  ;; @param {$"Age }\\00\\61"} v Years.',
  '  ;; @return {$"Age }\\00b"} Suffix differs.',
  '  (func $suffix (param $v $"Age }\\00a") (result $"Age }\\00a") local.get $v))',
].join("\r\n")

function checkTaggedTypes(report) {
  const [pair, copy] = report.symbols
  assert.deepEqual(pair.fields.map(f => [f.id, f.ty, f.value]), [
    ["pair/doc/param/v", unicodeAge, "Åge."],
    ["pair/doc/returns", unicodeAge + " " + escapedCode, "Pair."],
  ])
  for (const { span, value } of pair.fields) {
    assert.equal(Buffer.from(taggedTypes).subarray(span.start, span.end).toString(), value)
  }
  assert.deepEqual(copy.params, [["v", escapedAge]])
  assert.deepEqual(copy.results, [escapedAge])
  assert.deepEqual(report.symbols.at(-1).fields.map(f => [f.ty, f.value]), [
    ['$"Age }\\00\\61"', "Years."],
    ['$"Age }\\00b"', "Suffix differs."],
  ])
  assert.deepEqual(report.diagnostics.map(d => [d.code, d.span.line]), [
    ["DOC_PARAM_TYPE", 9], ["DOC_RETURN_TYPE", 10],
    ["DOC_PARAM_TYPE", 12], ["DOC_RETURN_TYPE", 13],
    ["DOC_RETURN_TYPE", 17],
  ])
}

function accessSignature(input, results, implementation = false, tags = []) {
  return [
    "(module $Access",
    implementation ? "  (distinct $Age i32) (distinct $Other i32) (distinct $i32 i32)" : "  ;; Read an age and code.",
    ...tags,
    "  (func $read (param $v " + input + ") (param $w $i32) (result " + results + ")" +
      (implementation ? " local.get $v local.get $w" : "") + "))",
  ].join("\r\n")
}
// Each tag matches its own declaration verbatim. Only merging the two
// sources requires decoding identifiers and comparing the result list.
const annotatedStub = accessSignature(escapedAge, escapedAge + " " + escapedCode, false, [
  "  ;; @param {" + escapedAge + "} v Years.",
  "  ;; @param {" + escapedCode + "} w Code.",
  "  ;; @returns {" + escapedAge + " " + escapedCode + "} Pair.",
])
const declarations = {
  "annotated.watt": accessSignature("$Age", "$Age $i32", true, [
    "  ;; @param {$Age} v Years.",
    "  ;; @returns {$Age $i32} Pair.",
  ]),
  "equal-types.watt": annotatedStub,
  "changed-prose.watt": annotatedStub.replace("Pair.", "Both values."),
  "access.watt": accessSignature("$Age", "$Age $i32", true),
  "escaped-access.watt": accessSignature(escapedAge, escapedAge + " " + escapedCode, true),
  "access-doc.watt": accessSignature("$Age", "$Age $i32"),
  "escaped-arg.watt": accessSignature(escapedAge, "$Age $i32"),
  "escaped-results.watt": accessSignature("$Age", escapedAge + " " + escapedCode),
  "other-arg.watt": accessSignature("$Other", "$Age $i32"),
  "other-result.watt": accessSignature("$Age", "$Other $i32"),
  "primitive.watt": accessSignature("$Age", "$Age i32"),
  "reversed.watt": accessSignature("$Age", "$i32 $Age"),
  "invoice.wat": '(module $invoice (func $pay (param $cost i32) (param $"fee" i32) (result i32) local.get 0))',
  "decl.wat": declaration('$"co\\73t"', "$fee"),
  "unnamed.wat": declaration("", '$"fee"'),
  "reordered.wat": declaration('$"fee"', "$cost"),
  "different.wat": declaration("$costs", '$"fee"'),
  "wrong-type.wat": declaration("$cost", '$"fee"', "i64"),
  "generic.watt": `(module $M
  (generic $g (param $T scalar)
    (func $g (param $"T" i32) (result i32) local.get 1))
  (specialize $ints $g i32)
  (func $plain (param $T i32) (result i32) local.get $T))`,
  "generic-doc.watt": `(module $M
  ;; Return the second value.
  (generic $g (param $T scalar)
    (func $g (param $"T" i32) (result i32)))
  (func $plain (param $T i32) (result i32)))`,
  "single.wat": `(module $M
  (func $g (param $T i32) (result i32) local.get $T)
  (func $plain (param $T i32) (result i32) local.get $T))`,
}
function checkDeclaration(doc) {
  doc("invoice.wat", "decl.wat", 0, report => {
    assert.deepEqual(report.symbols[0].params, [["cost", "i32"], ['"fee"', "i32"]])
    assert.deepEqual(report.symbols[0].fields.filter(f => f.kind === "doc").map(f => [f.file, f.value]),
      [["decl.wat", "Payment in cents."]])
  })
  for (const file of ["unnamed.wat", "reordered.wat", "different.wat", "wrong-type.wat"]) {
    doc("invoice.wat", file, 2)
  }
  for (const [status, stub] of ["equal-types.watt", "changed-prose.watt"].entries()) {
    doc("annotated.watt", stub, status, merged => {
      const tags = merged.symbols[0].fields.filter(f => f.ty)
      assert.deepEqual(tags.map(f => [f.id, f.ty, f.value, f.file]), [
        ["read/doc/param/v", "$Age", "Years.", undefined],
        ["read/doc/returns", "$Age $i32", "Pair.", undefined],
        ["read/doc/param/w", escapedCode, "Code.", stub],
      ])
      assert.deepEqual(merged.diagnostics.map(d => d.code), status ? ["DOC_CONFLICT"] : [])
      if (status) {
        const [d] = merged.diagnostics
        assert.equal(d.file, stub)
        assert.equal(read(stub).subarray(d.span.start, d.span.end).toString(), "Both values.")
        assert.deepEqual(d.related, ["annotated.watt", tags[1].span])
      }
    })
  }
  for (const [file, stub, first, second] of [
    ["access.watt", "escaped-arg.watt", "$Age", "$i32"],
    ["access.watt", "escaped-results.watt", "$Age", "$i32"],
    ["escaped-access.watt", "access-doc.watt", escapedAge, escapedCode],
  ]) {
    doc(file, stub, 0, ({ symbols }) => {
      const reader = symbols.find(symbol => symbol.name === "read")
      assert.deepEqual(reader.params, [["v", first], ["w", "$i32"]])
      assert.deepEqual(reader.results, [first, second])
      assert.ok(reader.fields.some(field => field.file === stub && field.value === "Read an age and code."))
    })
  }
  for (const stub of ["other-arg.watt", "other-result.watt", "primitive.watt", "reversed.watt"]) {
    doc("access.watt", stub, 2)
  }
  doc("generic.watt", "generic-doc.watt", 0, generic => {
    assert.deepEqual(generic.symbols.map(s => s.params), [
      [["", '$"T"'], ["", "i32"]], [["T", "i32"]],
    ])
    assert.ok(generic.symbols[0].fields.some(f => f.file === "generic-doc.watt" && f.value === "Return the second value."))
  })
  doc("generic.watt", "single.wat", 2)
  doc("single.wat", "generic.watt", 2)
}

function checkExternalDocs(prefix, before) {
  const pending = []
  let first = true
  function doc(file, stub, status, check) {
    const args = ["doc", file, "--external", stub, "--json", "--strict"]
    // Keep a cold positive argv control. A conflict or rejection terminates
    // a shell session, so always check its original status and streams alone.
    if (prefix === guest && !first && status === 0) {
      // These fixture paths must be single literal words on the shell line.
      for (const word of args) assert.match(word, /^[a-z0-9.-]+$/)
      pending.push({ command: args.join(" "), file, check })
      return
    }
    first = false
    const output = run([...prefix, ...args], undefined, status)
    if (status !== 2) check(JSON.parse(utf8.decode(output)))
  }
  checkDeclaration(doc)
  checkDollar(doc)
  checkFunctionDocs(prefix, doc)
  for (const [status, file] of ["same-doc.wat", "conflict.wat"].entries()) {
    doc("prices.wat", file, status, report => checkExternal(report, file, status))
  }

  // Split the 18 successful reports evenly under the ordinary shell limits.
  // Each command still checks its source and merges its own declaration.
  const perSession = 9
  assert.equal(pending.length, prefix === guest ? 18 : 0)
  for (let start = 0; start < pending.length; start += perSession) {
    const group = pending.slice(start, start + perSession)
    const commands = group.map(item => item.command)
    const output = run(guest.slice(0, -1), [...commands, "exit", ""].join("\n"))
    const lines = utf8.decode(output).split("\n")
    assert.equal(lines.pop(), "", "Expected a final newline after the last doc report")
    assert.equal(lines.length, group.length, commands.join("\n"))
    for (const [i, { command, file, check }] of group.entries()) {
      const report = JSON.parse(lines[i])
      assert.equal(report.file, file, command)
      assert.equal(report.revision, createHash("sha256").update(read(file)).digest("hex"), command)
      check(report)
    }
    assert.ok(read("qa.disk").equals(before), "doc modified the disk")
  }
}

// Validate the decoded name, not the ASCII spelling. Data may contain arbitrary bytes.
const byteCases = {
  ...copies,
  ...dollars,
  ...functionDocs,
  ...declarations,
  "prices.wat": prices,
  "same-doc.wat": stub,
  "conflict.wat": conflicting,
  "params.wat": documented,
  "incorrect.wat": incorrect,
  "tagged.watt": taggedTypes,
  "locals.wat": locals,
  "many.wat": "(module " + "(func (local $a i32))".repeat(101) + ")",
  "bad-use.wat": '(module (func (result i32) (local $Aa i32) (local.get $"A\\q")))',
  "types.wat": signatures,
  "slots.watt": scalarSlots,
  "copy.watt": '(module (func (export "identity") (param i32) (result i32) local.get 0))',
  "imported.watt": importedTypes,
  "controls.wat": controlsSource,
  "controls.json": JSON.stringify({
    revision: createHash("sha256").update(controlsSource).digest("hex"),
    edits: [{ id: "flat/code/const/0", old: "7", value: "8" }],
  }),
  "style.wat": [
    "(module",
    "  ;; Performs one operation.",
    '  (func (export "void") block (result i32) i32.const 5 end drop)',
    "  ;; Returns a value.",
    '  (func (export "value") (result i32) block (result i32) i32.const 5 end)',
    "  ;; Has an inline test.",
    '  (func (export "tested") (result i32) (test (args) (expect 5))',
    "    block (result i32) i32.const 5 end))",
    "",
  ].join("\n"),
  "wrong.wat": signatures.replace("{i32}", "{i64}"),
  "valid.wat": '(module (func (export "p\\c3\\a4")) (func (export "p\\00")) (memory 1) (data (i32.const 0) "\\ff"))',
  "invalid.wat": '(module (func (export "p\\ff")))',
  "partial.wat": '(module (func $f) (export "p\\c3" (func $f)))',
}
try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(dir, name)))
  writeFileSync(join(dir, "names.wat"), source)
  writeFileSync(join(dir, "missing.wat"), missing)
  for (const [file, text] of Object.entries(byteCases)) writeFileSync(join(dir, file), text)
  run(["disk", "create", "qa.disk", ...modules, "names.wat", "missing.wat", ...Object.keys(byteCases)])
  run(["build", "names.wat", "-o", "native.wasm"])
  run([...guest, "build", "names.wat", "guest.wasm"])
  for (const bytes of [read("native.wasm"), run(["disk", "cat", "qa.disk", "guest.wasm"])]) {
    const { exports } = new WebAssembly.Instance(new WebAssembly.Module(bytes))
    for (const [name, value] of expected) assert.equal(exports[name](), value)
  }

  run(["build", "branches.wat", "-o", "branches.wasm"])
  const probes = new WebAssembly.Instance(new WebAssembly.Module(read("branches.wasm"))).exports
  for (const [name, , zero, one] of controls) {
    assert.equal(probes[name](0), zero, name)
    assert.equal(probes[name](1), one, name)
  }
  const before = read("qa.disk")
  run(["build", "slots.watt", "-o", "slots.wasm"])
  const slots = new WebAssembly.Instance(new WebAssembly.Module(read("slots.wasm"))).exports
  for (const prefix of [[], guest]) checkExternalDocs(prefix, before)
  const duplicates = ["lint", "--duplicates", ...Object.keys(copies), "--json"]
  for (const prefix of [[], guest]) checkCopies(JSON.parse(utf8.decode(run([...prefix, ...duplicates]))))
  const lint = file => ["lint", file, "--json", "--strict"]
  const files = ["types.wat", "wrong.wat"]
  for (const [i, file] of files.entries()) {
    checkSignatures(JSON.parse(utf8.decode(run(lint(file), undefined, i))), i === 1)
  }
  checkLocals(JSON.parse(utf8.decode(run(lint("locals.wat"), undefined, 1))))
  run(lint("bad-use.wat"), undefined, 2)
  const docs = ["params.wat", "incorrect.wat"]
  for (const [i, file] of docs.entries()) {
    checkParams(JSON.parse(utf8.decode(run(lint(file), undefined, i))), i === 1)
  }
  const batch = [...files, "locals.wat", "bad-use.wat", ...docs, "controls.wat"].map(file => lint(file).join(" "))
  batch.push("lint style.wat --style --source-only --json")
  batch.push(lint("many.wat").join(" "))
  batch.push(lint("tagged.watt").join(" "))
  const reports = utf8.decode(run([...guest, "--lint-batch"], batch.join("\n") + "\n", 1)).trimEnd().split("\n")
  assert.equal(reports.length, 10)
  checkTaggedTypes(JSON.parse(utf8.decode(run(lint("tagged.watt"), undefined, 1))))
  checkTaggedTypes(JSON.parse(reports[9]))
  // Repeated signature scans on one line must preserve all visible columns
  // up to the diagnostic limit, including the final reported local.
  for (const text of [reports[8], utf8.decode(run(lint("many.wat"), undefined, 1))]) {
    const report = JSON.parse(text)
    assert.equal(report.omitted, 1)
    assert.equal(report.diagnostics.length, 100)
    let start = 0
    for (const d of report.diagnostics) {
      start = byteCases["many.wat"].indexOf("$a", start)
      assert.equal(d.code, "UNUSED_LOCAL")
      assert.deepEqual(d.span, { line: 1, column: start + 1, start, end: start + 2 })
      start += 2
    }
  }
  const style = JSON.parse(reports[7]).diagnostics
  assert.deepEqual(style.map(d => [d.code, d.span.line]), [["NO_INLINE_TEST", 5]])
  docs.forEach((_, i) => checkParams(JSON.parse(reports[4 + i]), i === 1))
  checkControlTypes(JSON.parse(utf8.decode(run(lint("controls.wat")))))
  checkControlTypes(JSON.parse(reports[6]))
  for (const prefix of [[], guest]) {
    const preview = run([...prefix, "patch", "controls.wat", "controls.json"])
    assert.equal(utf8.decode(preview), 'code "flat/code/const/0"\n- "7"\n+ "8"\n')
  }
  assert.equal(utf8.decode(read("controls.wat")), controlsSource)
  files.forEach((_, i) => checkSignatures(JSON.parse(reports[i]), i === 1))
  checkLocals(JSON.parse(reports[2]))
  // The guest retains its snapshot and the compiler's malformed escape.
  const bad = JSON.parse(reports[3])
  assert.deepEqual(bad.diagnostics.map(d => d.code), ["UNUSED_LOCAL", "INVALID_SOURCE"])
  assert.equal(bad.diagnostics[1].span.start, byteCases["bad-use.wat"].indexOf("q"))
  // Use one real shell session for all queries, including recovery after an invalid source.
  for (const file of ["invalid.wat", "partial.wat"]) {
    run(["query", file], undefined, 2)
    run([...guest, "query", file], undefined, 2)
  }
  const commands = ["query valid.wat", "query names.wat", "query missing.wat", "query imported.watt",
    "query slots.watt",
    "query names.wat --symbol velocity",
    "query names.wat --symbol distance"]
  const native = commands.map(command => JSON.parse(utf8.decode(run(command.split(" ")))))
  const output = run(guest.slice(0, -1), [...commands, "exit", ""].join("\n"))
  const shared = utf8.decode(output).trimEnd().split("\n").map(line => JSON.parse(line))
  for (const [valid, snapshot, invalid, imported, scalarReport, ...selected] of [native, shared]) {
    checkScalarSlots(scalarReport, slots)
    checkImportedTypes(imported)
    assert.deepEqual(valid.diagnostics, [])
    assert.deepEqual(valid.symbols.map(s => [s.name, ...s.exports]), [["pä", "pä"], ["p\0", "p\0"]])
    assert.deepEqual(snapshot.diagnostics, [])
    assert.deepEqual(snapshot.symbols.map(s => s.exports), expected.map(([name]) => [name]))
    for (const i of expected.keys()) {
      const symbol = snapshot.symbols[i]
      const line = 3 + 3 * i
      const text = lines[line - 1]
      const prefix = text.slice(0, text.indexOf("(func"))
      const start = source.indexOf(text) + Buffer.byteLength(prefix)
      const end = source.indexOf(text) + Buffer.byteLength(text)
      assert.deepEqual(symbol.span, { line, column: [...prefix].length + 1, start, end })
      if (i < 2) assert.deepEqual(selected[i].symbols, [symbol])
    }
    assert.deepEqual(invalid.symbols[0].exports, [])
    assert.deepEqual(invalid.diagnostics.map(d => d.code), ["INVALID_SOURCE"])
    const start = missing.indexOf('$"speed3"')
    assert.deepEqual(invalid.diagnostics[0].span, { line: 4, column: 28, start, end: start + 1 })
  }
  assert.deepEqual(read("names.wat"), source)
  assert.deepEqual(read("missing.wat"), missing)
  assert.ok(read("qa.disk").equals(before), "query modified the disk")
  console.log("Both query routes resolve standalone exports across quoted identifier spellings.")
} finally {
  rmSync(dir, { recursive: true, force: true })
}
