// Actual offline staged Studio adapters, with no server or policy bypass.
// Run uninstrumented timing and separate observable JS operation probes.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { hostPolicy } from "../../studio/site/worker/policy.mjs";
import { candidate, compile } from "../../studio/site/worker/wasm.mjs";
import { restoreIndexEntry } from "../../studio/site/worker/index-sources.mjs";

const [site, stagePin, workload, pairsText, ...extra] = process.argv.slice(2);
assert(site && /^[0-9a-f]{40,64}$/.test(stagePin ?? "") && !extra.length,
  "usage: transfer-cost.mjs STAGED_SITE VERIFIED_STAGE_PIN smoke|stream|mounted|index|editor PAIRS");
assert(["smoke", "stream", "mounted", "index", "editor"].includes(workload));
const pairs = Number(pairsText);
assert(Number.isSafeInteger(pairs) && pairs > 0);
assert(workload !== "smoke" || pairs === 1);
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const size = value => typeof value === "string" ? Buffer.byteLength(value) : value.byteLength;
const emit = row => console.log(JSON.stringify(row));
const bytes = {};
const modules = {};
const pins = {};
for (const name of ["compiler", "runtime", "source", "editor"]) {
  bytes[name] = readFileSync(join(site, "worker", name + ".wasm"));
  pins[name] = sha(bytes[name]);
  modules[name] = new WebAssembly.Module(bytes[name]);
}
const { compiler, runtime } = hostPolicy(modules, {});
const transferText = readFileSync(new URL("transfer.wat.txt", import.meta.url), "utf8");
const assembled = workload === "smoke" || workload === "stream" || workload === "mounted"
  ? compile(compiler, { "transfer.wat": transferText }, "transfer.wat") : null;
const args = ["probe.wasm", "μ"];
const dirs = Array.from({ length: 30 }, (_, i) => "d" + i);
const snapshot = { λ: new TextEncoder().encode("prior"), e: new Uint8Array() };
const frame = (...fields) => fields.reduce((n, field) => n + 4 + size(field), 0);
const amount = workload === "smoke" ? 1024 : 16384;
const indexText = '(module (; Value. ;) (func (export "value") (result i32) (test (args) (expect 7)) i32.const 7))\n' +
  ";; TODO: Check axis λ\t\r\n" + ";; retained source text\n".repeat(128);
const indexPin = sha(indexText);
const file = "probe.watt";
const requests = [{ id: 0, method: "initialize" }, { method: "initialized" },
  { method: "textDocument/didOpen", params: { textDocument: {
    uri: "untitled:λ", text: "(module (func $f))", version: 1 } } },
  { id: 1, method: "textDocument/documentSymbol", params: { textDocument: { uri: "untitled:λ" } } },
  { id: 2, method: "shutdown" }, { method: "exit" }];
const transcript = arm => requests.map(request => {
  const body = JSON.stringify(request);
  return (arm === "b" ? "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n" : "") +
    `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`;
}).join("");

async function run(arm) {
  if (["smoke", "stream", "mounted"].includes(workload)) {
    const mounted = workload === "mounted";
    const count = arm === "a" ? 1 : workload === "smoke" ? 2 : 16;
    const length = amount / count;
    const stdin = Buffer.alloc(1024);
    stdin.writeUInt32LE(mounted ? 1 : 0, 0);
    stdin.writeUInt32LE(length, 4);
    stdin.writeUInt32LE(count, 8);
    const files = mounted ? snapshot : {};
    const names = mounted ? dirs : [];
    const result = candidate(runtime, assembled, args, files, [], mounted ? 6 : 5, stdin, names);
    return {
      result, logical: {
        input_frame_bytes: frame(assembled, stdin, ...args, ...names, ...Object.entries(files).flat()),
        output_frame_bytes: 9 + size(result.stdout) + size(result.stderr) +
          [...result.writes].reduce((n, [name, data]) => n + 8 + size(name) + size(data), 0),
        verified_fixture_guest_import_calls: 1 + count + Number(mounted),
        guest_payload_bytes: amount, guest_write_calls: count,
      },
    };
  }
  if (workload === "index") {
    // Same exact private source tool and selected source. Only serialization
    // mode differs. Both paths go through the real candidate adapter.
    const fields = ["source.wasm", "index-entry", file, arm === "a" ? "json" : "meta", indexPin];
    const raw = candidate(runtime, bytes.source, fields, { [file]: indexText }, [], 2);
    assert.equal(raw.calls.length, 0);
    assert.equal(raw.writes.size, 0);
    const restored = arm === "a" ? raw.output : await restoreIndexEntry(raw.output, file, indexText, indexPin);
    return { result: restored, logical: {
      input_frame_bytes: frame(bytes.source, "", ...fields, file, indexText),
      output_frame_bytes: 8 + size(raw.output),
      final_report_bytes: size(restored), verified_fixture_guest_import_calls: null,
    } };
  }
  const input = transcript(arm);
  const raw = candidate(runtime, bytes.editor, [bytes.compiler, input], {}, [], 8, bytes.source);
  assert.equal(raw.calls.length, 0);
  assert.equal(raw.writes.size, 0);
  return { result: raw.output, logical: {
    input_frame_bytes: frame(bytes.editor, bytes.source, bytes.compiler, input),
    output_frame_bytes: 8 + size(raw.output),
    request_transcript_bytes: size(input), messages: requests.length,
    verified_fixture_guest_import_calls: null,
  } };
}

function check(result) {
  if (["smoke", "stream", "mounted"].includes(workload)) {
    const mounted = workload === "mounted";
    assert.deepEqual(result, { stdout: mounted ? "" : "x".repeat(amount),
      stderr: "", status: 0, writes: mounted
        ? new Map([["λ", new Uint8Array(amount).fill(120)]]) : new Map() });
    assert.deepEqual(snapshot, { λ: new TextEncoder().encode("prior"), e: new Uint8Array() });
    return sha(JSON.stringify({ stdout: result.stdout, stderr: result.stderr,
      status: result.status, writes: [...result.writes].map(([name, data]) => [name, sha(data)]) }));
  }
  if (workload === "index") {
    assert.equal(JSON.parse(result.split("\n")[1]).source, indexText);
  } else {
    assert(result.includes("Content-Length:"));
    assert(result.includes('"id":1'));
    assert(result.includes('"id":2'));
    assert(!result.includes('"error"'), result);
  }
  return sha(result);
}

// Observe only JS-visible logical operations in a separate diagnostic pass.
// This cannot see constructors, V8 allocation/copies, or private Wasmi calls.
// Restore every descriptor, even on failure. Never time the instrumented pass.
async function observe(arm) {
  const counts = {};
  const restore = [];
  function wrap(proto, name, key, bytesOf) {
    const original = proto[name];
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    counts[key] = { calls: 0, logical_bytes: 0 };
    Object.defineProperty(proto, name, { configurable: true, writable: true,
      value: function (...args) {
        const value = Reflect.apply(original, this, args);
        counts[key].calls++;
        counts[key].logical_bytes += bytesOf(args, value);
        return value;
      } });
    restore.push(() => descriptor ? Object.defineProperty(proto, name, descriptor) : delete proto[name]);
  }
  let row;
  try {
    wrap(Uint8Array.prototype, "set", "u8_set", args => args[0].length);
    wrap(Uint8Array.prototype, "slice", "u8_slice", (_, value) => value.byteLength);
    wrap(TextEncoder.prototype, "encode", "utf8_encode", (_, value) => value.byteLength);
    wrap(TextDecoder.prototype, "decode", "utf8_decode", args => args[0]?.byteLength ?? 0);
    row = await run(arm);
  } finally { for (const reset of restore.reverse()) reset(); }
  return { result_sha256: check(row.result), logical: row.logical, visible_js_operations: counts };
}

const memory = () => {
  const { rss, heapUsed, external, arrayBuffers } = process.memoryUsage();
  return { rss, heapUsed, external, arrayBuffers };
};
const reference = [await run("a"), await run("b")];
const expected = check(reference[0].result);
assert.equal(check(reference[1].result), expected);
emit({
  kind: "header", stage_pin: stagePin, artifact_sha256: pins,
  transfer_fixture_sha256: assembled && sha(assembled), node: process.version,
  v8: process.versions.v8, workload, pairs,
  scope: "offline staged V8 adapter, same outputs and guards; no accounting-off mode",
  physical_host_allocations: null, physical_copied_bytes: null, native_wasmi_call_counters: null,
});
for (let i = 0; i < pairs; i++) {
  for (const arm of i % 2 ? ["b", "a"] : ["a", "b"]) {
    const before = memory(), cpuStart = process.cpuUsage(), start = process.hrtime.bigint();
    const row = await run(arm);
    const wall_ns = Number(process.hrtime.bigint() - start);
    const cpu_us = process.cpuUsage(cpuStart), after = memory();
    const result_sha256 = check(row.result);
    assert.equal(result_sha256, expected);
    emit({ kind: "timed", pair: i + 1, arm, wall_ns, cpu_us, memory_before: before,
      memory_after: after, process_high_water_rss_kib: process.resourceUsage().maxRSS,
      result_sha256, logical: row.logical });
  }
}
for (const arm of ["a", "b"]) {
  const observed = await observe(arm);
  assert.equal(observed.result_sha256, expected);
  emit({ kind: "diagnostic", arm, ...observed });
}
emit({ kind: "end", result_sha256: expected, identical_outputs: true });
