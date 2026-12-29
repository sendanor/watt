// One guest boundary per invocation. Only the approved staged files are read.
// Every guest has a new memory and a single synthetic file, never host I/O.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const [stage, scope, ...rest] = process.argv.slice(2);
const limits = new Map([["fmt", 4 << 20], ["names", 1 << 20], ["helpers", 1024], ["escaped", 4 << 20]]);
assert(stage && limits.has(scope) && !rest.length, "usage: borrowed.mjs VERIFIED_STAGE fmt|names|helpers|escaped");
const sha = data => createHash("sha256").update(data).digest("hex");
const manifest = readFileSync(join(stage, "local-stage.json"));
assert.equal(sha(manifest), "c15ae3ddcd4d05889f74380b2c6957264786afc66c695c79953f8567c26eff20");
const { revision, files } = JSON.parse(manifest);
const path = "worker/source.wasm", bytes = readFileSync(join(stage, path));
assert.equal(sha(bytes), files[path]);
assert.equal(sha(bytes), "6adc35e460408ad3e8216928ca4fc2b25314d9f018b59a8f1974a0513b9ba20f");
const mod = new WebAssembly.Module(bytes);
const emit = row => console.log(JSON.stringify({ scope, ...row }));
emit({ kind: "header", revision, manifest_sha256: sha(manifest), module_sha256: sha(bytes), node: process.version });

function fixture(n) {
  if (scope === "fmt") {
    // Two spaces added before a single comment. Even the rejection has legal input size.
    const empty = "(module\r\n;;λ\r\n)\r\n";
    const source = empty.replace("λ", "λ" + "x".repeat(n - 2 - Buffer.byteLength(empty)));
    const formatted = source.replace(";;", "  ;;");
    assert.equal(Buffer.byteLength(formatted), n);
    return { args: ["fmt", "draft.watt", "--write"], source, stdout: "", formatted };
  }
  if (scope === "names") {
    // The raw export (two quotes and an escaped A) needs n-2 bytes.
    // The decoded name plus three 2-byte suffixes fills n bytes. Only
    // the final suffix overflows at +1, after the raw-name check succeeds.
    const name = "λ" + "x".repeat(n - 9);
    const token = '"' + name + '\\41"';
    assert.equal(Buffer.byteLength(token), n - 2);
    const source = '(module (func (export ' + token + ')) (func) (func) (func))';
    const stdout = [name + "A", "#1", "#2", "#3"].map(s => "## `" + s + "`\n\n").join("");
    return { args: ["doc", "draft.watt"], source, stdout };
  }
  if (scope === "escaped") {
    // A horizontal tab takes six bytes in the guest JSON spelling.
    const padding = n - '{"text":"(module)","origins":[]}\n'.length;
    const source = "(module" + "\t".repeat(Math.floor(padding / 6)) + " ".repeat(padding % 6) + ")";
    const stdout = JSON.stringify({ text: source, origins: [] }).replaceAll("\\t", "\\u0009") + "\n";
    assert.equal(Buffer.byteLength(stdout), n);
    return { args: ["expand", "draft.watt"], source, stdout };
  }
  // With no calls or pipelines, each macro owns one helper, one erased
  // span and one generated span. The 1025th declaration fails at reservation.
  let source = "(module\n", text = source;
  const origins = [];
  for (let i = 0; i < n; i++) {
    const field = "(macro $m" + i + ")", start = source.length, end = start + field.length;
    const site = { line: i + 2, column: 1, start, end };
    origins.push({ generated: { start, end }, site, definition: site, replaced: { start, end } });
    source += field + "\n";
    text += " ".repeat(field.length) + "\n";
  }
  const replaced = { start: source.length, end: source.length };
  for (let i = 0; i < n; i++) {
    const start = text.length, { site } = origins[i];
    text += "\n(func $__watt_" + i + ")";
    origins.push({ generated: { start, end: text.length }, site, definition: site, replaced });
  }
  const stdout = JSON.stringify({ text: text + ")", origins }).replaceAll("\\n", "\\u000a") + "\n";
  return { args: ["expand", "draft.watt"], source: source + ")", stdout };
}

function run(label, n, reject) {
  const { args, source, stdout, formatted } = fixture(n);
  const input = Buffer.from(source), before = sha(input);
  assert(input.length < 4 << 20);
  const argv = ["source.wasm", ...args].map(s => Buffer.from(s + "\0"));
  const writes = new Map([[1, []], [2, []], [5, []]]);
  let instance, status = 0, offset = 0, state = 0, total = 0, transfers = 0;
  const mem = () => Buffer.from(instance.exports.memory.buffer);
  const put = (p, v) => mem().writeUInt32LE(v, p);
  const stop = {};
  function transfer(vec, count, remaining) {
    assert.equal(count, 1);
    assert(++transfers < 100000);
    const p = mem().readUInt32LE(vec);
    const length = Math.min(257, mem().readUInt32LE(vec + 4), remaining);
    assert(p + length <= mem().length);
    return mem().subarray(p, p + length);
  }
  const wasi = {
    args_sizes_get(c, b) { put(c, argv.length); put(b, Buffer.concat(argv).length); return 0; },
    args_get(p, at) { for (const arg of argv) { put(p, at); mem().set(arg, at); p += 4; at += arg.length; } return 0; },
    path_open(dir, lookup, p, len, flags, rights, inherit, opts, fd) {
      assert.equal(mem().subarray(p, p + len).toString(), "draft.watt");
      assert(state === 0 || (state === 2 && formatted && !reject));
      assert.deepEqual([dir, lookup, flags, rights, inherit, opts], [3, 0, state ? 9 : 0, state ? 64n : 2n, 0n, 0]);
      put(fd, state ? 5 : 4); state++; return 0;
    },
    fd_read(fd, vec, count, done) {
      assert.equal(fd, 4); assert.equal(state, 1);
      const data = transfer(vec, count, input.length - offset);
      data.set(input.subarray(offset, offset + data.length));
      offset += data.length; put(done, data.length); return 0;
    },
    fd_write(fd, vec, count, done) {
      assert(fd === 1 || fd === 2 || (fd === 5 && state === 3));
      const data = transfer(vec, count, 4 << 20);
      total += data.length; assert(total <= 4 << 20);
      writes.get(fd).push(Buffer.from(data)); put(done, data.length); return 0;
    },
    fd_close(fd) { assert((state === 1 && fd === 4) || (state === 3 && fd === 5)); state++; return 0; },
    proc_exit(code) { status = code; throw stop; }
  };
  instance = new WebAssembly.Instance(mod, { wasi_snapshot_preview1: wasi });
  try { instance.exports._start(); } catch (e) { if (e !== stop) throw e; }
  const [out, err, file] = Array.from(writes.values(), parts => Buffer.concat(parts));
  assert.equal(offset, input.length); assert.equal(sha(input), before);
  assert.equal(status, reject ? 2 : 0);
  assert.equal(state, formatted && !reject ? 4 : 2);
  assert.equal(err.toString(), reject ? "Source tool capacity exceeded.\n" : "");
  assert.equal(sha(out), sha(reject ? "" : stdout));
  assert.equal(sha(file), sha(reject ? "" : formatted ?? ""));
  emit({ kind: "case", label, n, status, input_bytes: offset, input_sha256: before, transfers,
    stdout_bytes: out.length, stdout_sha256: sha(out), stderr: err.toString(), write_opens: state === 4 ? 1 : 0,
    final_file_sha256: state === 4 ? sha(file) : before });
}

const limit = limits.get(scope);
run("below", limit - 1, false);
run("exact", limit, false);
run("excess", limit + 1, true);
run("fresh", scope === "helpers" ? 1 : 64, false);
emit({ kind: "end", cases: 4, pass: true });
