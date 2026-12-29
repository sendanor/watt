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
  ["signature", "frames", "modules", "linked-bytes", "linked-tokens", "stack", "stack-native"].includes(scope) && !extra.length,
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
({ signature: signatures, frames, modules, "linked-bytes": linkedBytes,
  "linked-tokens": linkedTokens, stack, "stack-native": stackNative })[scope]();
emit({ kind: "end", scope, pass: true, wall_ms: performance.now() - elapsedStart });
