import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync as read } from "node:fs";
import { commit, snapshot } from "./site/worker/disk.mjs";
import { indexSources, restoreIndexEntry } from "./site/worker/index-sources.mjs";
import { runtimeExports } from "./site/worker/policy.mjs";
import { encode, tool } from "./site/worker/toolset.mjs";
import { compile } from "./site/worker/wasm.mjs";

const hash = text => createHash("sha256").update(text).digest("hex");
const file = "axis.watt";
const source = ';; λ😀 / "quoted" \\n \t\r\n(module\n' +
  '  ;; @param {i32} v Sample\r\n' +
  '  (func $id (export "id") (param $v i32) (result i32)\n' +
  '    (test (args 7) (expect 7)) local.get $v))\r' +
  ';; TODO: Check axis\n;; FIXME: Confirm units\n';
const pin = hash(source);
const invalid = /Invalid private index entry\./;

export function indexTransferTests({ modules, env, post, dir }) {
  // Always get the public oracle from the real, unmodified json path.
  function entry(mode, text, requested = "", reader = null) {
    const args = ["source.wasm", "index-entry", file, mode, requested];
    const { output, writes } = tool(modules, reader, "source", args, { [file]: text }, []);
    assert.equal(writes.size, 0);
    return output;
  }
  const join = parts => tool(modules, null, "source",
    ["source.wasm", "index-join", "parts"], { parts }, []).output;

  // Change only a literal in the private copy, retaining its exact size.
  function variant(literal, firstByte) {
    const bytes = Buffer.from(modules.sourceBytes);
    const offset = bytes.indexOf(literal + "\0");
    assert(offset >= 0);
    bytes[offset] = firstByte;
    return { source: encode(bytes) };
  }

  test("checked index and duplicate bindings accept memory64 beyond the V8 page limit", async () => {
    const caller = name => `(module
      (import-source "lib.watt" "value" (func $get (result i32)))
      (memory i64 281474976710656 281474976710656 shared)
      (func $${name} (result i32) call $get i32.const 2 i32.add))`;
    const files = {
      "first.watt": caller("one"), "second.watt": caller("two"),
      "lib.watt": '(module (func (export "value") (result i32) i32.const 40))',
    };
    const selected = Object.keys(files).join("\n");
    const bytes = compile(modules.compiler, files, "first.watt");
    assert.equal(WebAssembly.validate(bytes), false, "expected the V8 memory64 limit");
    const pinned = { index: true, source: encode(modules.sourceBytes), compiler: encode(modules.compilerBytes) };
    for (const toolset of [null, pinned]) {
      const disk = { files, directories: [], toolset };
      const before = hash(JSON.stringify(disk));
      const run = async mode => JSON.parse(await indexSources(modules, disk, "", ["index", mode, ".", selected]));
      assert.deepEqual((await run("json")).entries.map(row => row.file), Object.keys(files));
      const exact = (await run("duplicates")).groups.filter(group => group.kind === "exact");
      assert.deepEqual(exact.map(group => group.occurrences.map(row => row.path)), [["first.watt", "second.watt"]]);
      assert.equal(hash(JSON.stringify(disk)), before);
    }
  });

  test("bundled index rejects malformed products and consumes each private buffer once", async () => {
    const vm = runtimeExports(modules.runtime);
    const check = bytes => {
      const offset = vm.prepare_product(bytes.length);
      new Uint8Array(vm.memory.buffer, offset, bytes.length).set(bytes);
      return vm.valid_product();
    };
    const empty = Buffer.from("0061736d01000000", "hex");
    assert.equal(check(empty), 1);
    assert.equal(vm.valid_product(), 0);
    assert.equal(check(empty.subarray(0, 7)), 0);
    assert.equal(vm.valid_product(), 0);
    assert.equal(check(empty), 1);
    assert.throws(() => runtimeExports(modules.runtime).prepare_product((4 << 20) + 1), WebAssembly.RuntimeError);

    // This test-only WASI writer emits a truncated module under the exact
    // output name requested by both commands. The source files are valid.
    const template = read("tests/strip-compiler.wat.txt", "utf8")
      .replace('"out.wasm"', '"result.wasm"')
      .replace("(i32.const 64) (i32.const 8)", "(i32.const 64) (i32.const 11)");
    // The address selects memory32 in a mixed-width module. Change only
    // the offset from 2^32 - 1 to 2^32, preserving section and body sizes.
    const mixed = Buffer.from(compile(modules.compiler, {
      "mixed.watt": "(module (memory i64 0) (memory 1) (func i32.const 0 i32.atomic.load 1 offset=4294967295 drop))",
    }, "mixed.watt"));
    const at = mixed.indexOf(Buffer.from("fe104201ffffffff0f", "hex"));
    assert.ok(at >= 0);
    assert.equal(check(mixed), 1);
    mixed.set(Buffer.from("8080808010", "hex"), at + 4);
    assert.equal(check(mixed), 0);
    assert.equal(vm.valid_product(), 0);
    assert.equal(check(empty), 1);
    const files = {
      "main.watt": '(module (import-source "lib.watt" "f" (func $f)))',
      "lib.watt": '(module (func (export "f")))',
    };
    const disk = { files, directories: [], revision: 1, artifacts: { "kept.wasm": encode(empty) } };
    const before = hash(JSON.stringify(disk));
    for (const invalid of [empty.subarray(0, 7), mixed]) {
      const payload = [...invalid].map(b => "\\" + b.toString(16).padStart(2, "0")).join("");
      const writer = template.replace(/\(data \(i32.const 128\)[^)]*\)/, `(data (i32.const 128) "${payload}")`)
        .replace("(i32.const 63)", `(i32.const ${invalid.length})`);
      const code = compile(modules.compiler, { "writer.wat": writer }, "writer.wat");
      const compiler = new WebAssembly.Module(code);
      const pinned = { index: true, source: encode(modules.sourceBytes), compiler: encode(code) };
      for (const [mode, reason] of [["json", /Invalid index module/], ["duplicates", /Invalid binding module/]]) {
        const plan = ["index", mode, ".", "main.watt\nlib.watt"];
        await assert.rejects(indexSources({ ...modules, compiler }, disk, "", plan), reason);
        await assert.rejects(indexSources(modules, { ...disk, toolset: pinned }, "", plan),
          mode === "duplicates" ? reason : /compiler: (Expected a core WebAssembly module|atomic offset out of range)/);
        assert.equal(hash(JSON.stringify(disk)), before);
      }
    }
    const oversized = template.replace('(memory (export "memory") 1)', '(memory (export "memory") 65)')
      .replace("(i32.const 63)", "(i32.const 4194305)");
    const compiler = new WebAssembly.Module(compile(modules.compiler, { "large.wat": oversized }, "large.wat"));
    await assert.rejects(indexSources({ ...modules, compiler }, disk, "",
      ["index", "json", ".", "main.watt\nlib.watt"]), /Invalid index module/);
    assert.equal(hash(JSON.stringify(disk)), before);
  });

  test("private index transfer restores exact UTF-8 bytes, fields, tasks and suite rules", async () => {
    const reader = { source: encode(modules.sourceBytes) };
    const meta = entry("meta", source, pin, reader);
    const [header, record, ...tail] = meta.split("\n");
    assert.equal(header, '"' + file + '":"' + pin + '"');
    assert.deepEqual(tail, [""]);
    const data = JSON.parse(record);
    assert.equal(data.source, null);
    assert.equal(data.sourceBytes, Buffer.byteLength(source));
    assert(data.sourceBytes > source.length);
    assert.deepEqual(data.tasks.map(task => task[0]), ["TODO", "FIXME"]);
    assert.equal(data.rules.tests.length, 1);
    assert(data.symbols[0].fields.some(field => field.kind === "test"));
    const expected = entry("json", source, pin);
    assert(expected.includes("\\u0009\\u000d\\u000a"));
    assert.equal(await restoreIndexEntry(meta, file, source, pin), expected);
    const suite = read("examples/agent/checks.watt", "utf8");
    const checks = await restoreIndexEntry(entry("meta", suite), file, suite);
    assert.equal(checks, entry("json", suite));
    assert.equal(JSON.parse(checks.split("\n")[1]).rules.tests.length, 2);
    assert.throws(() => entry("meta", "(module", pin), /PIN_MISMATCH/);
    assert.throws(() => entry("metadata", source), /Invalid source tool arguments/);
  });

  test("private index transfer rejects malformed, mixed and foreign records", async () => {
    const meta = entry("meta", source);
    const [header, record] = meta.split("\n");
    function change(edit) {
      const row = JSON.parse(record);
      edit(row);
      return header + "\n" + JSON.stringify(row) + "\n";
    }
    const damaged = variant('null,"sourceBytes":', 0xff);
    assert.throws(() => entry("meta", source, pin, damaged), TypeError);
    assert.equal(entry("json", source, pin, damaged), entry("json", source));
    const other = "else.watt";
    for (const bad of [
      meta.slice(0, -1), meta + meta, header + "\n{\n", entry("json", source),
      meta.replace(file, other), meta.replace(pin, hash("other")),
      meta.replace('"file":', '"file":"bad.watt","file":'),
      change(r => r.file = other), change(r => r.sha256 = hash("wrong")),
      change(r => r.sourceBytes = source.length), change(r => r.source = source),
      change(r => r.extra = true), change(r => r.symbols[0].extra = true),
      change(r => r.symbols[0].span.end = r.sourceBytes + 1),
      change(r => r.tasks[0][3] = other), change(r => r.tasks[0][1] = "\ud800"),
      change(r => r.rules.tests[0][0] = 0), change(r => r.rules.coverage = 101),
    ]) await assert.rejects(restoreIndexEntry(bad, file, source), invalid);
    for (const text of [source.replace("7", "8"), "\ud800", "\0"])
      await assert.rejects(restoreIndexEntry(meta, file, text), invalid);
    await assert.rejects(restoreIndexEntry(meta, file, source, hash("wrong")), invalid);
    await assert.rejects(restoreIndexEntry(meta, "../axis.watt", source), invalid);
    await assert.rejects(indexSources(modules, { files: { [file]: source }, directories: [] },
      "", ["index", "meta", ".", file]), invalid);
  });

  test("private index transfer publishes no partial report or writes after a late pin error", async () => {
    const owner = "index-transfer";
    const files = { [file]: source, "next.watt": "(module)" };
    const toolset = {
      folder: "bootstrap", revision: 1, index: true, paired: true, policy: true,
      source: encode(modules.sourceBytes), compiler: encode(modules.compilerBytes),
      shell: encode(read(dir + "/worker/watt.wasm")),
    };
    await commit(env.DB, owner, { revision: 0, directories: [], files, toolset,
      artifacts: { "kept.json": encode(Buffer.from("{}")) } });
    const before = await snapshot(env.DB, owner);
    const cmd = last => post({ action: "shell", raw: "index --json " + file + "@" + pin +
      " next.watt" + last, revision: 1 }, owner);
    const failed = await cmd("@" + pin);
    assert.match(failed.error, /PIN_MISMATCH/);
    assert(!failed.output);
    assert.deepEqual(await snapshot(env.DB, owner), before);
    const result = await cmd("");
    assert.equal(result.passed, true, result.error);
    const plan = ["index", "json", ".", file + "\nnext.watt"];
    const expected = await indexSources(modules, { files, directories: [] }, "", plan);
    assert.equal(result.output, expected);
    assert.deepEqual(await snapshot(env.DB, owner), before);

    // An equally sized custom tool that recognizes only the old json mode
    // must keep receiving json. Never probe an unknown tool with meta.
    const legacy = { ...toolset, ...variant("meta", "M".charCodeAt(0)) };
    assert.throws(() => entry("meta", source, pin, legacy), /Invalid source tool arguments/);
    const disk = { files, directories: [], toolset: legacy };
    assert.equal(await indexSources(modules, disk, "", ["index", "json", ".", file]),
      join(entry("json", source)));
  });

  test("private index checks serialized bytes through both real tool boundaries", async () => {
    const toolset = {
      index: true, source: encode(modules.sourceBytes), compiler: encode(modules.compilerBytes),
    };
    const plan = ["index", "json", ".", file];
    const request = text => {
      const disk = { files: { [file]: text }, directories: [], toolset, revision: 1,
        artifacts: { "prior.wasm": "AGFzbQEAAAA=" } };
      const before = hash(JSON.stringify(disk));
      return indexSources(modules, disk, "", plan).finally(() =>
        assert.equal(hash(JSON.stringify(disk)), before));
    };
    // A task is present in both records. A plain comment occurs only in the
    // public JSON. Tabs expand to six bytes and lambda occupies two in UTF-8.
    const fill = n => "\t".repeat(Math.floor(n / 6)) + "x".repeat(n % 6);
    for (const framed of [true, false]) {
      const cap = framed ? 1 << 20 : 4 << 20;
      const base = framed ? "(module)\n;; FIXME: λ" + "\t".repeat(100000) : "(module)\n;; λ";
      const size = text => framed ? 8 + Buffer.byteLength(entry("meta", text)) :
        Buffer.byteLength(join(entry("json", text)));
      // A non-whitespace terminator keeps trailing tabs in the task text.
      const below = base + fill(cap - 1 - size(base + "x")) + "x";
      for (const [text, bytes] of [[below, cap - 1], [below + "x", cap]]) {
        const expected = join(entry("json", text));
        assert.equal(size(text), bytes);
        const actual = await request(text);
        // Keep multi-megabyte payloads out of failure messages.
        assert.equal(hash(actual), hash(expected));
        assert.equal(Buffer.byteLength(actual), Buffer.byteLength(expected));
      }
      const over = below + "xx";
      if (framed) {
        assert.equal(size(over), cap + 1);
      } else {
        const length = text => Buffer.byteLength(entry("json", text));
        assert.equal(length(over), length(below) + 2);
      }
      await assert.rejects(request(over), framed ?
        /compiler: Tool I\/O limit or invalid request/ : /Source tool capacity exceeded/);
    }
  });

  test("private index transfer keeps the framed 1 MiB and joined 4 MiB limits", async () => {
    // Each tab adds six public bytes. Only the task comment adds them to
    // metadata too. Generate boundary records in the bundled source tool.
    const fill = n => "\t".repeat(Math.floor(n / 6)) + "x".repeat(n % 6);
    const task = "(module)\n;; TODO: λ" + "\t".repeat(100000);
    const room = (1 << 20) - 8 - Buffer.byteLength(entry("meta", task + "x"));
    const full = task + fill(room) + "x";
    const record = entry("meta", full);
    assert.equal(Buffer.byteLength(record) + 8, 1 << 20);
    assert.equal(await restoreIndexEntry(record, file, full), entry("json", full));
    const tooBig = entry("meta", full + "x");
    assert.equal(Buffer.byteLength(tooBig) + 8, (1 << 20) + 1);
    await assert.rejects(restoreIndexEntry(tooBig, file, full + "x"), invalid);

    const restore = text => restoreIndexEntry(entry("meta", text), file, text);
    const base = "(module)\n;; λ";
    const text = base + fill((4 << 20) - Buffer.byteLength(join(await restore(base))));
    const parts = await restore(text);
    const report = join(parts);
    assert.equal(Buffer.byteLength(report), 4 << 20);
    assert.equal(JSON.parse(report).entries[0].source, text);
    const over = await restore(text + "x");
    assert.equal(Buffer.byteLength(over), Buffer.byteLength(parts) + 1);
    assert.throws(() => join(over), /Source tool capacity exceeded/);
    const disk = { files: { [file]: text, "more.watt": "(module)" }, directories: [] };
    await assert.rejects(indexSources(modules, disk, "", ["index", "json", ".", file + "\nmore.watt"]),
      /Index exceeds 4 MiB/);
  });
}
