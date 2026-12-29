// Fixed guest compiler capacity diagnostic on a sealed WASI compiler.
// Does not alter compiler bytes, limits, or any production toolchain.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { WASI } from "node:wasi";

const [compilerPath, pin, scratch, scope, nativeCli, ...extra] = process.argv.slice(2);
assert(compilerPath && /^[0-9a-f]{40,64}$/.test(pin ?? "") && scratch &&
  ["signature", "frames", "modules", "linked-bytes", "linked-tokens", "stack", "stack-native", "type-only", "encoded-data", "escaped-label", "specialization"].includes(scope) && !extra.length,
"usage: compiler-arena-capacity.mjs COMPILER.wasm VERIFIED_PIN EMPTY_SCRATCH SCOPE [APPROVED_NATIVE_CLI]");
const sha = data => createHash("sha256").update(data).digest("hex");
const binary = readFileSync(compilerPath);
const compiler = new WebAssembly.Module(binary);
assert(WebAssembly.Module.imports(compiler).every(i => i.module === "wasi_snapshot_preview1"));
const root = resolve(scratch);
assert.deepEqual(readdirSync(root), [], "expected empty private scratch");
const work = join(root, "guest");
mkdirSync(work, { mode: 0o700 });
const input = join(work, "in.watt"), output = join(work, "out.wasm");
const elapsedStart = performance.now();
const emit = row => console.log(JSON.stringify(row));
const capacity = "compiler: capacity exceeded\n";
emit({ kind: "header", pin, compiler_sha256: sha(binary), node: process.version,
  scope, native_control_sha256: nativeCli ? sha(readFileSync(nativeCli)) : null });
let serial = 0;

function build(label, source, rejected, check, errorPattern = capacity) {
  const prior = rejected ? readFileSync(output) : null;
  writeFileSync(input, source);
  const stdoutPath = join(root, `case-${++serial}.stdout`);
  const stderrPath = join(root, `case-${serial}.stderr`);
  const stdout = openSync(stdoutPath, "wx", 0o600);
  const stderr = openSync(stderrPath, "wx", 0o600);
  let status, initialPages, finalPages;
  const start = performance.now();
  try {
    const wasi = new WASI({ version: "preview1", args: ["compiler", "build", "in.watt", "-o", "out.wasm"],
      preopens: { "/home": work }, returnOnExit: true, stdout, stderr });
    const instance = new WebAssembly.Instance(compiler, wasi.getImportObject());
    initialPages = instance.exports.memory.buffer.byteLength / 65536;
    status = wasi.start(instance);
    finalPages = instance.exports.memory.buffer.byteLength / 65536;
  } finally { closeSync(stdout); closeSync(stderr); }
  const diagnostic = readFileSync(stderrPath, "utf8");
  assert.equal(readFileSync(stdoutPath).length, 0, label);
  assert.equal(readFileSync(input, "utf8"), source, label);
  const current = existsSync(output) ? readFileSync(output) : null;
  emit({ kind: "case", label, expected_rejection: rejected, status, diagnostic,
    source_bytes: Buffer.byteLength(source), source_sha256: sha(source),
    initial_pages: initialPages, final_pages: finalPages,
    output_sha256: current && sha(current), previous_sha256: prior && sha(prior),
    wall_ms: performance.now() - start });
  assert.equal(status, rejected ? 2 : 0, C(label, diagnostic));
  if (rejected) {
    if (typeof errorPattern === "string") assert.equal(diagnostic, errorPattern, label);
    else assert.match(diagnostic, errorPattern, label);
    assert.deepEqual(current, prior, label);
  } else {
    assert.equal(diagnostic, "", label);
    assert(current && WebAssembly.validate(current), label);
    check?.(current);
  }
  return current;
}
function C(label, message) { return label + "\n" + message; }
function exported(bytes, name, args, expected) {
  const func = new WebAssembly.Instance(new WebAssembly.Module(bytes), {}).exports[name];
  assert.equal(func.length, args.length);
  assert.deepEqual(func(...args), expected);
}
function recovery(label) {
  build(label + "/recovery", '(module (func (export "probe") (result i32) i32.const 123))',
    false, bytes => exported(bytes, "probe", [], 123));
}

function signature(params, results, declared) {
  const param = params ? "(param " + "i32 ".repeat(params) + ")" : "";
  const result = results ? "(result " + "i32 ".repeat(results) + ")" : "";
  const body = Array.from({ length: results }, (_, i) => "i32.const " + (i + 1)).join(" ");
  return declared
    ? `(module (type $T (func ${param} ${result})) (func (export "probe") (type $T) ${body}))`
    : `(module (func (export "probe") ${param} ${result} ${body}))`;
}
function signatureCheck(params, results) {
  return bytes => exported(bytes, "probe", Array(params).fill(0),
    results === 0 ? undefined : results === 1 ? 1 : Array.from({ length: results }, (_, i) => i + 1));
}
function signatures() {
  for (const [mode, params, declared] of [
    ["params", 0, false], ["mixed", 64, false], ["declared", 64, true],
  ]) {
    for (const total of [125, 126, 127]) {
      const p = mode === "params" ? total : params, r = total - p;
      build(`${mode}/${p}+${r}`, signature(p, r, declared), total > 126, signatureCheck(p, r));
    }
    recovery(mode);
  }
  if (nativeCli) {
    // A native WAT validator need not share the guest's fixed 128-byte
    // signature arena. Verify what the actual pinned CLI does, separately.
    const native = join(root, "native");
    mkdirSync(native, { mode: 0o700 });
    const source = signature(64, 63, false);
    writeFileSync(join(native, "in.wat"), source);
    const result = spawnSync(nativeCli, ["build", "in.wat", "-o", "out.wasm", "--no-cache"],
      { cwd: native, timeout: 5000, encoding: "utf8", maxBuffer: 1 << 20 });
    emit({ kind: "native_control", params: 64, results: 63, status: result.status,
      error: result.error?.message ?? null, stdout: result.stdout, stderr: result.stderr,
      source_sha256: sha(source), output_sha256: existsSync(join(native, "out.wasm"))
        ? sha(readFileSync(join(native, "out.wasm"))) : null });
    assert.ifError(result.error);
    assert.equal(result.status, 0);
    const bytes = readFileSync(join(native, "out.wasm"));
    assert(WebAssembly.validate(bytes));
    signatureCheck(64, 63)(bytes);
  }
}
function frames() {
  // Flat syntax avoids the lexical parenthesis-nesting limit; only the
  // semantic structured-control frame stack is varied.
  for (const count of [127, 128, 129]) {
    const source = '(module (func (export "probe") (result i32) ' +
      "block ".repeat(count) + "nop " + "end ".repeat(count) + "i32.const 42))";
    build("flat-frames/" + count, source, count > 128, bytes => exported(bytes, "probe", [], 42));
  }
  recovery("flat-frames");
}
function imports(count) {
  return Array.from({ length: count }, (_, i) =>
    `(import-source "m${i}.watt" "value" (func $m${i} (result i32)))`).join("\n");
}
function modules() {
  for (let i = 0; i < 64; i++)
    writeFileSync(join(work, `m${i}.watt`), '(module (func (export "value") (result i32) i32.const 1))');
  for (const live of [63, 64, 65]) {
    const count = live - 1; // root itself occupies a live module record
    const calls = Array.from({ length: count }, (_, i) => "call $m" + i).join(" ");
    const source = `(module ${imports(count)} (func (export "probe") (result i32) ${calls} ${"i32.add ".repeat(count - 1)}))`;
    build("live-modules/" + live, source, live > 64, bytes => exported(bytes, "probe", [], count));
  }
  recovery("live-modules");
}
const linkedRoot = '(module (import-source "dep.watt" "value" (func $dep (result i32))) (func (export "probe") (result i32) call $dep))';
const dep = '(module (func (export "value") (result i32) i32.const 1))';
function linkedBytes() {
  const rootSize = 491520;
  let previous;
  for (const total of [983038, 983039, 983040]) {
    const source = linkedRoot.padEnd(rootSize, " ");
    const dependency = dep.padEnd(total - rootSize, " ");
    writeFileSync(join(work, "dep.watt"), dependency);
    assert.equal(Buffer.byteLength(source) + Buffer.byteLength(dependency), total);
    emit({ kind: "linked_input", total_bytes: total, dependency_bytes: Buffer.byteLength(dependency),
      dependency_sha256: sha(dependency) });
    const current = build("linked-bytes/" + total, source, total > 983039,
      bytes => exported(bytes, "probe", [], 1),
      /compiler: read needs at least 983040 source bytes \(limit 983039\)/);
    if (previous) assert.deepEqual(current, previous);
    previous = current; // padding alone cannot change the accepted module
  }
  recovery("linked-bytes");
}
function tokens(text) {
  // Only for the generated ASCII fixture: no comments, escaping or nested
  // quoted strings. Each list marker, bare atom and quoted name is one token.
  return text.match(/"[^"]*"|[()]|[^\s()]+/g).length;
}
function linkedTokens() {
  const base = '(module (func (export "value") (result i32) ';
  const tail = "i32.const 1))";
  const fixed = tokens(linkedRoot) + tokens(base + tail);
  for (const total of [131068, 131069, 131070]) {
    const dependency = base + "nop ".repeat(total - fixed) + tail;
    writeFileSync(join(work, "dep.watt"), dependency);
    assert.equal(tokens(linkedRoot) + tokens(dependency), total);
    assert(Buffer.byteLength(linkedRoot) + Buffer.byteLength(dependency) < 983039);
    emit({ kind: "linked_input", total_tokens: total, dependency_tokens: tokens(dependency),
      dependency_sha256: sha(dependency) });
    build("linked-tokens/" + total, linkedRoot, total > 131069,
      bytes => exported(bytes, "probe", [], 1),
      /compiler: scan needs at least 131070 tokens \(limit 131069\)/);
  }
  recovery("linked-tokens");
}

function stackSource(height) {
  // A 126-result call amplifies stack demand without using the 131,069
  // token arena first. 520 calls leave 65,520 values. The last 15/16/17
  // constants isolate the 65,536-word stack boundary. Drop every value
  // so each candidate is valid WAT independently of the guest capacity.
  const signature = "(result " + "i32 ".repeat(126) + ")";
  const body = "i32.const 0 ".repeat(126);
  return `(module (func $many ${signature} ${body}) (func (export "probe") (result i32) ` +
    "call $many ".repeat(520) + "i32.const 0 ".repeat(height - 65520) +
    "drop ".repeat(height) + "i32.const 42))";
}
function stack() {
  for (const height of [65535, 65536, 65537]) {
    const source = stackSource(height);
    assert(tokens(source) < 131069 && Buffer.byteLength(source) < 983039);
    emit({ kind: "stack_demand", height, tokens: tokens(source), source_bytes: Buffer.byteLength(source),
      amplifying_calls: 520, results_per_call: 126 });
    // Validate the full emitted Wasm through V8 without unnecessarily
    // compiling/executing the giant stack workload in the reference host.
    build("operand-stack/" + height, source, height > 65536);
  }
  recovery("operand-stack");
}

function stackNative() {
  assert(nativeCli, "supply the reviewed native CLI");
  const source = stackSource(65537);
  const native = join(root, "native");
  mkdirSync(native, { mode: 0o700 });
  writeFileSync(join(native, "in.wat"), source);
  const result = spawnSync(nativeCli, ["build", "in.wat", "-o", "out.wasm", "--no-cache"],
    { cwd: native, timeout: 5000, encoding: "utf8", maxBuffer: 1 << 20 });
  const emitted = existsSync(join(native, "out.wasm")) && readFileSync(join(native, "out.wasm"));
  const valid = emitted && WebAssembly.validate(emitted);
  emit({ kind: "native_control", stack_height: 65537, status: result.status,
    error: result.error?.message ?? null, stdout: result.stdout, stderr: result.stderr,
    source_sha256: sha(source), output_sha256: emitted ? sha(emitted) : null,
    reference_validated: valid });
  assert.ifError(result.error);
  assert.equal(result.status, 0);
  assert(valid);
}
function typeOnly() {
  // Each distinct dependency has a real body; only the type edge is used.
  for (let i = 0; i < 65; i++)
    writeFileSync(join(work, `type${i}.watt`), `(module (func (export "value") (param i32) (result i32) local.get 0 i32.const ${i + 1} i32.add))`);
  function source(count, link, mismatch = false) {
    const edges = Array.from({ length: count }, (_, i) =>
      `(import-source "type${i}.watt" "value" (type $T${i} (func (param ${mismatch && i === count - 1 ? "i64" : "i32"}) (result i32))))`).join("\n");
    return `(module ${edges} ${link ? '(import-source "type0.watt" "value" (func $real (type $T0)))' : ''}
      (func $local (type $T${count - 1}) local.get 0 i32.const 2 i32.mul)
      (func (export "probe") (result i32) i32.const 21 call $local ${link ? 'call $real' : ''}))`;
  }
  function localFunctionCount(bytes) {
    let cursor = 8;
    function u32() {
      let value = 0;
      for (let shift = 0; shift < 35; shift += 7) {
        const byte = bytes[cursor++];
        assert(byte !== undefined && (shift < 28 || byte <= 15));
        value += (byte & 127) * 2 ** shift;
        if (!(byte & 128)) return value;
      }
      assert.fail("invalid u32");
    }
    while (cursor < bytes.length) {
      const id = bytes[cursor++], size = u32(), end = cursor + size;
      assert(end <= bytes.length);
      if (id === 3) return u32();
      cursor = end;
    }
    assert.fail("missing function section");
  }
  function check(link) {
    return bytes => {
      const module = new WebAssembly.Module(bytes);
      assert.deepEqual(WebAssembly.Module.imports(module), []);
      assert.equal(localFunctionCount(bytes), link ? 3 : 2);
      assert.deepEqual(WebAssembly.Module.exports(module), [{ name: "probe", kind: "function" }]);
      exported(bytes, "probe", [], link ? 43 : 42);
    };
  }
  let previous;
  for (const count of [63, 64, 65]) {
    const bytes = build(`type-only/${count}`, source(count, false), false, check(false));
    if (previous) assert.deepEqual(bytes, previous);
    previous = bytes;
  }
  const linked = build("type-only/65+runtime-relink", source(65, true), false, check(true));
  build("type-only/late-signature-mismatch", source(65, false, true), true, undefined,
    /in\.watt: compiler: invalid or unsupported source near byte [0-9]+\n/);
  assert.deepEqual(build("type-only/recovery", source(65, true), false, check(true)), linked);
}

function encodedData() {
  // Active memory-0 segment: one flag byte, three initializer bytes
  // (i32.const 0; end), then the compiler's five-byte patched size.
  // The vector count and section header are added in the assembly arena.
  const overhead = 1 + 3 + 5;
  function fixture(n) {
    const pattern = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    const payload = (pattern.repeat(Math.ceil((n - 4) / pattern.length))).slice(0, n - 4) + "TAIL";
    assert.equal(Buffer.byteLength(payload), n);
    const source = `(module (memory (export "memory") 5) (data (i32.const 0) "${payload}") (func (export "probe") (result i32) i32.const 42))`;
    return { source, payload: Buffer.from(payload) };
  }
  function observe(bytes, payload, expectedSize = null) {
    let cursor = 8;
    function u32() {
      let value = 0;
      for (let shift = 0; shift < 35; shift += 7) {
        const byte = bytes[cursor++];
        assert(byte !== undefined && (shift < 28 || byte <= 15));
        value += (byte & 127) * 2 ** shift;
        if (!(byte & 128)) return value;
      }
      assert.fail("invalid u32");
    }
    let sectionLength;
    while (cursor < bytes.length) {
      const id = bytes[cursor++], length = u32(), end = cursor + length;
      assert(end <= bytes.length);
      if (id === 11) {
        sectionLength = length;
        assert.equal(u32(), 1);
        assert.equal(u32(), 0);
        assert.deepEqual(bytes.subarray(cursor, cursor + 3), Buffer.from([0x41, 0, 0x0b]));
        cursor += 3;
        const lengthStart = cursor;
        assert.equal(u32(), payload.length);
        if (expectedSize !== null) assert.equal(cursor - lengthStart, 5);
        assert.deepEqual(bytes.subarray(cursor, end), payload);
        if (expectedSize !== null) assert.equal(length, expectedSize + 1);
      }
      cursor = end;
    }
    assert(sectionLength !== undefined);
    const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), {});
    assert.equal(instance.exports.probe(), 42);
    const memory = Buffer.from(instance.exports.memory.buffer);
    assert.deepEqual(memory.subarray(0, payload.length), payload);
    assert.equal(memory[payload.length], 0);
    emit({ kind: "encoded_data", section_payload_bytes: sectionLength, data_bytes: payload.length,
      data_sha256: sha(payload), expected_arena_bytes: expectedSize });
  }
  for (const demand of [262143, 262144, 262145]) {
    const { source, payload } = fixture(demand - overhead);
    build(`data-section/${demand}`, source, demand > 262144,
      bytes => observe(bytes, payload, demand));
  }
  recovery("data-section");
  if (nativeCli) {
    const { source, payload } = fixture(262145 - overhead);
    const native = join(root, "native");
    mkdirSync(native, { mode: 0o700 });
    writeFileSync(join(native, "in.wat"), source);
    const result = spawnSync(nativeCli, ["build", "in.wat", "-o", "out.wasm", "--no-cache"],
      { cwd: native, timeout: 5000, encoding: "utf8", maxBuffer: 1 << 20 });
    const emitted = existsSync(join(native, "out.wasm")) && readFileSync(join(native, "out.wasm"));
    emit({ kind: "native_control", data_bytes: payload.length, status: result.status,
      error: result.error?.message ?? null, stdout: result.stdout, stderr: result.stderr,
      source_sha256: sha(source), output_sha256: emitted ? sha(emitted) : null });
    assert.ifError(result.error);
    assert.equal(result.status, 0);
    assert(emitted && WebAssembly.validate(emitted));
    observe(emitted, payload);
  }
}

function escapedLabel() {
  const target = "p#@%é";
  const escapedTarget = "p%23%40%25é";
  const files = ["suite.wasm", "module.wasm", "cases.json"];
  const outputs = () => files.map(file => existsSync(join(work, file)) ? readFileSync(join(work, file)) : null);
  function run(length, rejected) {
    const label = "#@%" + "%".repeat(162) + "x".repeat(length - 511);
    const id = `test_${escapedTarget}@#%40%25${"%25".repeat(162)}${"x".repeat(length - 511)}`;
    assert.equal(Buffer.byteLength(id), length);
    assert(Buffer.byteLength(target + "$" + label) < 507);
    const value = rejected ? 43 : 42;
    const source = `(module (func (export "${target}") (result i32) (test $${label} (args) (expect ${value})) i32.const ${value}))`;
    const prior = outputs();
    writeFileSync(input, source);
    const stdoutPath = join(root, `case-${++serial}.stdout`);
    const stderrPath = join(root, `case-${serial}.stderr`);
    const stdout = openSync(stdoutPath, "wx", 0o600);
    const stderr = openSync(stderrPath, "wx", 0o600);
    const start = performance.now();
    let status, initialPages, finalPages;
    try {
      const wasi = new WASI({ version: "preview1", args: ["compiler", "test", "--emit-wasm", "in.watt",
        "-o", files[0], "--module", files[1], "--cases", files[2]],
        preopens: { "/home": work }, returnOnExit: true, stdout, stderr });
      const instance = new WebAssembly.Instance(compiler, wasi.getImportObject());
      initialPages = instance.exports.memory.buffer.byteLength / 65536;
      status = wasi.start(instance);
      finalPages = instance.exports.memory.buffer.byteLength / 65536;
    } finally { closeSync(stdout); closeSync(stderr); }
    const diagnostic = readFileSync(stderrPath, "utf8"), current = outputs();
    assert.equal(readFileSync(stdoutPath).length, 0);
    assert.equal(readFileSync(input, "utf8"), source);
    emit({ kind: "escaped_label", encoded_bytes: length, raw_name_bytes: Buffer.byteLength(target + "$" + label),
      status, diagnostic, source_sha256: sha(source), initial_pages: initialPages, final_pages: finalPages,
      outputs: Object.fromEntries(files.map((file, i) => [file, current[i] && sha(current[i])])),
      previous: Object.fromEntries(files.map((file, i) => [file, prior[i] && sha(prior[i])])), wall_ms: performance.now() - start });
    assert.equal(status, rejected ? 2 : 0, diagnostic);
    if (rejected) {
      assert.equal(diagnostic, `in.watt: compiler: test name exceeds 512 bytes near byte ${Buffer.byteLength(source.slice(0, source.indexOf("(test ")))}\n`);
      assert.deepEqual(current, prior);
    } else {
      assert.equal(diagnostic, "");
      const [suite, production, cases] = current;
      assert(WebAssembly.validate(production) && WebAssembly.validate(suite));
      const exports = new WebAssembly.Instance(new WebAssembly.Module(production)).exports;
      assert.equal(exports[target](), 42);
      const checks = new WebAssembly.Instance(new WebAssembly.Module(suite), { target: exports }).exports;
      assert.deepEqual(Object.keys(checks), [id]);
      assert.equal(checks[id](), 1);
      const entries = JSON.parse(cases);
      assert.equal(entries.length, 1);
      assert.equal(entries[0].id, id);
      assert.equal(entries[0].export, id);
      assert.equal(entries[0].target, target);
      assert.deepEqual(entries[0].args, []);
      assert.equal(entries[0].expect, 42);
    }
    return current;
  }
  run(511, false);
  const atLimit = run(512, false);
  run(513, true);
  assert.deepEqual(run(512, false), atLimit);
}

function specialization() {
  // Four distinct canonical scalar arguments need four private token
  // copies. An alias of i32 must share the first one and emit no fifth.
  const body = '(func $id (param $x $T) (result $T) ' + "nop ".repeat(26000) + 'local.get $x)';
  const copied = tokens(body);
  function source(demand, cacheInstead = false) {
    const begin = `(module (alias $Integer i32) (generic $id (param $T scalar) ${body})
      (specialize $id32 $id i32) (specialize $same $id $Integer)
      (specialize $id64 $id i64) (specialize $idF32 $id f32)
      (specialize $idF64 $id ${cacheInstead ? "i32" : "f64"})
      (export "id32" (func $id32)) (export "same" (func $same))
      (export "id64" (func $id64)) (export "idF32" (func $idF32)) (export "last" (func $idF64))
      (func (export "probe") (result i32) `;
    const end = 'i32.const 42))';
    const padding = demand - 4 * copied - tokens(begin + end);
    assert(padding >= 0);
    const text = begin + "nop ".repeat(padding) + end;
    assert.equal(tokens(text) + 4 * copied, demand);
    assert(tokens(text) < 131069 && Buffer.byteLength(text) < 983039);
    const distinct = cacheInstead ? 3 : 4;
    emit({ kind: "specialization_demand", source_tokens: tokens(text), template_tokens: copied,
      unique_canonical_copies: distinct, alias_cache_hits: cacheInstead ? 2 : 1,
      total_arena_tokens: tokens(text) + distinct * copied, source_bytes: Buffer.byteLength(text),
      copied_token_bytes: 16 * distinct * copied });
    return text;
  }
  function check(cacheInstead = false) {
    return bytes => {
      const module = new WebAssembly.Module(bytes), instance = new WebAssembly.Instance(module, {});
      assert.deepEqual(WebAssembly.Module.imports(module), []);
      const e = instance.exports;
      assert.deepEqual(Object.keys(e).sort(), ["id32", "same", "id64", "idF32", "last", "probe"].sort());
      assert.equal(e.id32, e.same);
      assert.equal(e.id32(42), 42);
      assert.equal(e.id64(1234567890123n), 1234567890123n);
      assert.equal(e.idF32(1.25), 1.25);
      assert.equal(e.last(7.5), cacheInstead ? 7 : 7.5);
      if (cacheInstead) assert.equal(e.last, e.id32);
      else assert.notEqual(e.last, e.id32);
      assert.equal(e.probe(), 42);
    };
  }
  for (const demand of [131068, 131069, 131070]) {
    build(`specialization/${demand}`, source(demand), demand > 131069, check());
  }
  // Same number of scanned tokens and same large template; only change a
  // distinct fourth key into an existing canonical key. This avoids one
  // 26,000-token private copy, rather than reducing the source pressure.
  build("specialization/cache-control", source(131070, true), false, check(true));
  recovery("specialization");
}

({ signature: signatures, frames, modules, "linked-bytes": linkedBytes,
  "linked-tokens": linkedTokens, stack, "stack-native": stackNative, "type-only": typeOnly, "encoded-data": encodedData, "escaped-label": escapedLabel, "specialization": specialization })[scope]();
emit({ kind: "end", scope, pass: true, wall_ms: performance.now() - elapsedStart });
