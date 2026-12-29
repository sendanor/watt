// Offline exact staged trusted editor. No user source, network, or live disk.
// Field calls exercise guest primitives; LSP uses the real Studio adapter.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { hostPolicy } from "../../studio/site/worker/policy.mjs";
import { candidate } from "../../studio/site/worker/wasm.mjs";

const [site, pin, scope, ...rest] = process.argv.slice(2);
assert(site && /^[0-9a-f]{40,64}$/.test(pin ?? "") &&
  ["field", "lsp", "document"].includes(scope) && !rest.length,
"usage: editor-capacity.mjs STAGED_SITE VERIFIED_STAGE_PIN field|lsp|document");
const sha = value => createHash("sha256").update(value).digest("hex");
const bytes = {}, modules = {}, hashes = {};
for (const name of ["editor", "source", "compiler", "runtime"]) {
  bytes[name] = readFileSync(join(site, "worker", name + ".wasm"));
  hashes[name] = sha(bytes[name]);
  modules[name] = new WebAssembly.Module(bytes[name]);
}
const emit = row => console.log(JSON.stringify(row));
emit({ kind: "header", pin, hashes, node: process.version, scope });
const PAGE = 65536, ARENA = 4 << 20;
const FIELD = 3 * PAGE, VALUES = FIELD + ARENA;
const encoder = new TextEncoder();
const trap = WebAssembly.RuntimeError;
const fresh = () => {
  assert.deepEqual(WebAssembly.Module.imports(modules.editor), []);
  return new WebAssembly.Instance(modules.editor).exports;
};
const memory = vm => new Uint8Array(vm.memory.buffer);
function define(vm, id, n, fill = 120) {
  const name = encoder.encode(id);
  assert(name.length <= PAGE && n <= PAGE);
  memory(vm).set(name, PAGE);
  memory(vm).fill(fill, 2 * PAGE, 2 * PAGE + n);
  vm.define(name.length, n);
}
function find(vm, id) {
  const name = encoder.encode(id);
  memory(vm).set(name, PAGE);
  return vm.find(name.length);
}
function read(vm, handle, length, fill = 120) {
  assert.equal(vm.read(handle, length), length);
  assert(memory(vm).subarray(2 * PAGE, 2 * PAGE + length).every(b => b === fill));
}
function replace(vm, handle, n, fill = 120) {
  assert(n <= PAGE);
  memory(vm).fill(fill, 2 * PAGE, 2 * PAGE + n);
  vm.replace(handle, n);
}

function fields() {
  // Both independent staging buffers, including true page boundary.
  for (const n of [PAGE - 1, PAGE]) {
    const vm = fresh();
    const id = "k".repeat(n);
    define(vm, id, n);
    read(vm, find(vm, id), n);
    emit({ kind: "field", check: "staging", bytes: n, accepted: true });
  }
  for (const args of [[PAGE + 1, 0], [1, PAGE + 1]]) {
    assert.throws(() => fresh().define(...args), trap);
    emit({ kind: "field", check: "staging", args, accepted: false });
  }
  let vm = fresh();
  define(vm, "x", 1);
  // Release cannot recycle a handle or authorize another lookup.
  for (let i = 1; i <= 256; i++) {
    const handle = find(vm, "x");
    assert.equal(handle, i);
    read(vm, handle, 1);
    vm.release(handle);
    if (i >= 255) emit({ kind: "field", check: "issued_handles", count: i, accepted: true });
  }
  assert.throws(() => find(vm, "x"), trap);
  emit({ kind: "field", check: "issued_handles", count: 257, accepted: false });
  vm = fresh();
  define(vm, "x", 1);
  const stale = find(vm, "x");
  vm.release(stale);
  assert.throws(() => vm.read(stale, 1), trap);
  vm = fresh();
  define(vm, "x", 1);
  assert.equal(find(vm, "x"), 1);
  emit({ kind: "field", check: "stale_handle_and_fresh_recovery", pass: true });

  // 63 x (12-byte header + 3-byte ID + full page), then precisely
  // fill the remaining original-field arena with one smaller record.
  const finalValue = ARENA - 63 * (12 + 3 + PAGE) - 12 - 3;
  assert(finalValue > 0 && finalValue < PAGE);
  for (const delta of [-1, 0, 1]) {
    vm = fresh();
    for (let i = 0; i < 63; i++) define(vm, "f" + String(i).padStart(2, "0"), PAGE, i + 1);
    if (delta > 0) assert.throws(() => define(vm, "end", finalValue + delta), trap);
    else {
      define(vm, "end", finalValue + delta);
      const pointer = FIELD + 63 * (12 + 3 + PAGE);
      assert.equal(new DataView(vm.memory.buffer).getUint32(pointer, true), VALUES + delta);
      read(vm, find(vm, "end"), finalValue + delta);
    }
    emit({ kind: "field", check: "original_arena", bytes: ARENA + delta, accepted: delta <= 0 });
  }

  // Descriptor count isolated from replacement byte demand (empty values).
  for (const count of [255, 256, 257]) {
    vm = fresh();
    define(vm, "x", 1);
    const handle = find(vm, "x");
    for (let i = 0; i < Math.min(count, 256); i++) replace(vm, handle, 0);
    if (count > 256) assert.throws(() => replace(vm, handle, 0), trap);
    else assert.equal(vm.finish(), count);
    emit({ kind: "field", check: "proposal_descriptors", count, accepted: count <= 256 });
  }
  for (const delta of [-1, 0, 1]) {
    vm = fresh();
    define(vm, "x", 1);
    const handle = find(vm, "x");
    for (let i = 0; i < 63; i++) replace(vm, handle, PAGE);
    replace(vm, handle, delta < 0 ? PAGE - 1 : PAGE);
    if (delta > 0) assert.throws(() => replace(vm, handle, 1), trap);
    else {
      assert.equal(vm.finish(), 64);
      const view = new DataView(vm.memory.buffer);
      const last = 2048 + 63 * 12;
      assert.equal(view.getUint32(last + 4, true) + view.getUint32(last + 8, true),
        VALUES + ARENA + delta);
      assert.equal(memory(vm)[VALUES + ARENA + delta - 1], 120);
    }
    emit({ kind: "field", check: "replacement_arena", bytes: ARENA + delta, accepted: delta <= 0 });
  }

  // Nonempty reads consume length+1. Leave a single byte for an
  // empty read, then the next zero-byte read must trap.
  vm = fresh();
  define(vm, "big", PAGE - 1);
  define(vm, "last", PAGE - 2);
  define(vm, "empty", 0);
  const big = find(vm, "big"), last = find(vm, "last"), empty = find(vm, "empty");
  for (let i = 0; i < 63; i++) read(vm, big, PAGE - 1);
  read(vm, last, PAGE - 2);
  emit({ kind: "field", check: "read_budget", charged_bytes: ARENA - 1, accepted: true });
  read(vm, empty, 0);
  emit({ kind: "field", check: "read_budget", charged_bytes: ARENA, accepted: true });
  assert.throws(() => vm.read(empty, 0), trap);
  emit({ kind: "field", check: "read_budget", charged_bytes: ARENA + 1, accepted: false });
  vm = fresh();
  define(vm, "empty", 0);
  read(vm, find(vm, "empty"), 0);
  emit({ kind: "field", check: "fresh_after_denial", pass: true });
}

const DOCUMENT_BYTES = 8 << 20;
function documentRecord(vm, slot) {
  const view = new DataView(vm.memory.buffer);
  return {
    ptr: view.getUint32(slot, true),
    body: view.getUint32(slot + 4, true),
    uri: view.getUint32(slot + 8, true),
    version: view.getBigInt64(slot + 16, true),
  };
}
function putDocument(vm, slot, uri, size, version, fill) {
  const name = encoder.encode(uri);
  const handle = vm.reserve(slot, name.length, size, BigInt(version));
  if (handle < 0) return handle;
  const record = documentRecord(vm, handle);
  assert.equal(record.body, size);
  assert.equal(record.uri, name.length);
  assert.equal(record.version, BigInt(version));
  // Mirror the trusted adapter's body followed by URI writes.
  memory(vm).fill(fill, record.ptr, record.ptr + size);
  memory(vm).set(name, record.ptr + size);
  return handle;
}
function locate(vm, uri) {
  const name = encoder.encode(uri);
  let result = 0;
  for (let offset = 0; offset < name.length; offset += PAGE) {
    memory(vm).set(name.subarray(offset, offset + PAGE), PAGE);
    result = vm.lookup(name.length, offset);
    if (offset + PAGE < name.length) assert.equal(result, 0);
  }
  return result;
}
function documentDigest(vm, slot) {
  const { ptr, body, uri } = documentRecord(vm, slot);
  return sha(memory(vm).subarray(ptr, ptr + body + uri));
}
function documentChecks() {
  let vm = fresh();
  const slots = [];
  for (let i = 0; i < 256; i++) {
    const uri = "file:///doc" + i;
    const slot = putDocument(vm, 0, uri, 1, 1, i);
    assert.equal(slot, 16384 + i * 24);
    slots.push(slot);
    if (i >= 254)
      emit({ kind: "document", check: "live_slots", count: i + 1, accepted: true });
  }
  assert.equal(putDocument(vm, 0, "file:///overflow", 1, 1, 1), -1);
  emit({ kind: "document", check: "live_slots", count: 257, accepted: false });
  const retained = documentDigest(vm, slots[255]);
  vm.close(slots[127]);
  assert.equal(locate(vm, "file:///doc127"), 0);
  assert.equal(locate(vm, "file:///doc255"), slots[255]);
  assert.equal(documentDigest(vm, slots[255]), retained);
  assert.equal(putDocument(vm, 0, "file:///reused", 1, 2, 1), slots[127]);
  assert.equal(locate(vm, "file:///reused"), slots[127]);
  emit({ kind: "document", check: "slot_compaction_and_reuse", pass: true });

  vm = fresh();
  const aName = "file:///a", bName = "file:///b";
  const aSize = PAGE - 1;
  const a = putDocument(vm, 0, aName, aSize, 1, 65);
  const aTotal = aSize + sizeOf(aName);
  const aHash = documentDigest(vm, a);
  const bMax = DOCUMENT_BYTES - aTotal - sizeOf(bName);
  const b = putDocument(vm, 0, bName, bMax - 1, 1, 66);
  assert(b > 0);
  emit({ kind: "document", check: "aggregate_bytes", bytes: DOCUMENT_BYTES - 1, accepted: true });
  assert.equal(putDocument(vm, b, bName, bMax, 2, 67), b);
  assert.equal(documentRecord(vm, b).ptr + bMax + sizeOf(bName), FIELD + DOCUMENT_BYTES);
  emit({ kind: "document", check: "aggregate_bytes", bytes: DOCUMENT_BYTES, accepted: true });
  const exact = documentRecord(vm, b);
  // A same-size replacement at exact capacity updates version and body
  // in place, rather than needing a second arena-sized allocation.
  assert.equal(putDocument(vm, b, bName, bMax, 3, 68), b);
  assert.equal(documentRecord(vm, b).ptr, exact.ptr);
  const before = documentRecord(vm, b);
  const beforeHash = documentDigest(vm, b);
  assert.equal(putDocument(vm, b, bName, bMax + 1, 4, 69), -2);
  assert.deepEqual(documentRecord(vm, b), before);
  assert.equal(documentDigest(vm, b), beforeHash);
  assert.equal(documentDigest(vm, a), aHash);
  assert.equal(locate(vm, aName), a);
  assert.equal(locate(vm, bName), b);
  emit({ kind: "document", check: "aggregate_bytes", bytes: DOCUMENT_BYTES + 1,
    accepted: false, prior_body_uri_sha256: beforeHash, version_preserved: "3" });
  emit({ kind: "document", check: "same_size_exact_replacement_and_failed_resize_rollback", pass: true });
  vm.close(a);
  assert.equal(locate(vm, aName), 0);
  assert.equal(locate(vm, bName), b);
  assert.equal(documentRecord(vm, b).ptr, FIELD);
  assert.equal(documentDigest(vm, b), beforeHash);
  assert.equal(putDocument(vm, 0, aName, aSize, 5, 65), a);
  assert.equal(documentDigest(vm, a), aHash);
  assert.equal(documentDigest(vm, b), beforeHash);
  emit({ kind: "document", check: "aggregate_compaction_and_reopen", pass: true });

  // Exercise the real 64KiB lookup chunk boundary with a multibyte
  // URI split across chunks and a CRLF split in the retained body.
  vm = fresh();
  const lead = putDocument(vm, 0, "lead", 3, 1, 76);
  const long = "u".repeat(PAGE - 1) + "λtail";
  const body = Buffer.concat([Buffer.alloc(PAGE - 1, 65), Buffer.from("\r\nB")]);
  const slot = putDocument(vm, 0, long, body.length, 1, 0);
  memory(vm).set(body, documentRecord(vm, slot).ptr);
  const content = documentDigest(vm, slot);
  assert.equal(locate(vm, long), slot);
  assert.equal(locate(vm, long.replace("tail", "fail")), 0);
  vm.close(lead);
  assert.equal(locate(vm, long), slot);
  assert.equal(documentDigest(vm, slot), content);
  vm.close(slot);
  assert.equal(locate(vm, long), 0);
  const reopened = putDocument(vm, 0, long, body.length, 2, 0);
  memory(vm).set(body, documentRecord(vm, reopened).ptr);
  assert.equal(locate(vm, long), reopened);
  assert.equal(documentDigest(vm, reopened), content);
  emit({ kind: "document", check: "split_utf8_uri_and_crlf_body", uri_bytes: sizeOf(long),
    body_bytes: body.length, sha256: content, pass: true });

  // The decoder's change helper consumes chunks of accepted edit flags.
  memory(vm).fill(2, PAGE, 2 * PAGE);
  assert.equal(vm.change(0, PAGE - 1), PAGE - 1);
  assert.equal(vm.change(0, PAGE), PAGE);
  assert.equal(vm.change(DOCUMENT_BYTES - 1, 0), DOCUMENT_BYTES - 1);
  assert.equal(vm.change(DOCUMENT_BYTES, 0), DOCUMENT_BYTES);
  memory(vm)[PAGE] = 0;
  assert.equal(vm.change(0, 1), -1);
  assert.equal(documentDigest(vm, reopened), content);
  // A production adapter discards an instance on a trap. Use separate
  // disposable instances for the two malformed capability calls.
  assert.throws(() => fresh().change(0, PAGE + 1), trap);
  assert.throws(() => fresh().change(DOCUMENT_BYTES + 1, 0), trap);
  emit({ kind: "document", check: "change_chunk_and_offset_boundaries", pass: true });
}
const sizeOf = text => Buffer.byteLength(text);

function wire(body, extraHeader = "") {
  const header = extraHeader + `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n`;
  return { header, body, text: header + body };
}
const end = [
  wire('{"method":"initialized"}'),
  wire('{"id":2,"method":"shutdown"}'),
  wire('{"method":"exit"}'),
];
function lsp(first, env = {}) {
  const input = first.text + end.map(x => x.text).join("");
  const output = candidate(hostPolicy(modules, env).runtime, bytes.editor,
    [bytes.compiler, input], {}, [], 8, bytes.source);
  assert.equal(output.calls.length, 0);
  assert.equal(output.writes.size, 0);
  assert(output.output.includes('"id":1'));
  assert(output.output.includes('"id":2'));
  assert(!output.output.includes('"error"'), output.output);
  return output.output;
}
function denied(action, reason) {
  let message;
  assert.throws(action, error => { message = error.message; return reason.test(message); });
  return message;
}
function lspChecks() {
  const init = nested => wire('{"id":1,"method":"initialize","ignored":' + nested + '}');
  const standard = init("0");
  const expected = lsp(standard);
  for (const container of ["object", "array"]) {
    // Root object enters at depth 0, first nested container at depth 1.
    // The guest accepts depth<127; 126 nested containers fit.
    for (const n of [125, 126, 127]) {
      const value = container === "object"
        ? '{"ignored":'.repeat(n) + "0" + "}".repeat(n)
        : "[".repeat(n) + "0" + "]".repeat(n);
      const first = init(value);
      if (n === 127) {
        const error = denied(() => lsp(first), /unreachable/i);
        emit({ kind: "lsp", check: "json_depth", container, nested: n, accepted: false, error });
        assert.equal(lsp(standard), expected);
      } else {
        const actual = lsp(first);
        assert.equal(actual, expected);
        emit({ kind: "lsp", check: "json_depth", container, nested: n, accepted: true, reply_sha256: sha(actual) });
      }
    }
  }
  // Measure the actual max UTF-8 header/body lengths of this whole session,
  // then change only the host-owned frame grant by one byte.
  const first = wire('{"id":1,"method":"initialize","ignored":"' + "λ".repeat(32) + '"}',
    "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n");
  const maxHeader = Math.max(...[first, ...end].map(x => Buffer.byteLength(x.header)));
  const maxBody = Math.max(...[first, ...end].map(x => Buffer.byteLength(x.body)));
  for (const [key, limit, reason] of [
    ["WATT_LSP_HEADER_BYTES", maxHeader, /invalid LSP header|truncated or oversized LSP header|unreachable/i],
    ["WATT_LSP_BODY_BYTES", maxBody, /LSP body exceeds WATT_LSP_BODY_BYTES/],
  ]) {
    for (const delta of [-1, 0, 1]) {
      const env = { [key]: String(limit + delta) };
      if (delta < 0) {
        const error = denied(() => lsp(first, env), reason);
        emit({ kind: "lsp", check: key, grant: limit + delta, accepted: false, error });
        assert.equal(lsp(standard), expected);
      } else {
        const output = lsp(first, env);
        assert.equal(output, expected);
        emit({ kind: "lsp", check: key, grant: limit + delta, accepted: true, reply_sha256: sha(output) });
      }
    }
  }
  emit({ kind: "lsp", check: "fresh_after_denial", pass: true });
}

if (scope === "field") fields();
else if (scope === "document") documentChecks();
else lspChecks();
emit({ kind: "end", scope, pass: true });
