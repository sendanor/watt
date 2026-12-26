// Run the same source query through the native CLI, the WATTLE shell and
// both language servers. The disk and the source are read-only fixtures.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { defaultHostEnv } from "./default-host-env.mjs";

const cli = resolve(process.env.WATT || "target/debug/watt");
const modules = ["watt.wasm", "source.wasm", "compiler.wasm", "editor.wasm"];
assert.equal(process.argv.length, modules.length + 2, "Supply the shell, source, compiler and editor modules");
const work = mkdtempSync(join(tmpdir(), "watt-record-query-"));
const source = `(module
  (macro $echo (param $v i32) (result i32) (local.get $v))
  (distinct $Count i32)
  (; café 🛶 ;) (record $Coast (size 512)
    (field $first $Count offset=0)
    (field $bores (readonly i64) offset=472))
  (record $Pair (field $first i32) (field $last i64))
  (func $size (export "size") (result i32) ($echo (sizeof $Coast))))
`.replaceAll("\n", "\r\n");
const bad = source.replace("offset=472", "offset=473");
const draft = source.replace("offset=472", "offset=480");
const sha = data => createHash("sha256").update(data).digest("hex");

function span(text, snippet) {
  const pos = text.indexOf(snippet);
  assert.notEqual(pos, -1);
  const prefix = text.slice(0, pos).split("\n");
  const start = Buffer.byteLength(text.slice(0, pos));
  return {
    line: prefix.length,
    column: [...prefix.at(-1)].length + 1,
    start,
    end: start + Buffer.byteLength(snippet),
  };
}

function checkCoast(report, file, text, offset) {
  const first = "(field $first $Count offset=0)";
  const bores = "(field $bores (readonly i64) offset=" + offset + ")";
  const record = "(record $Coast (size 512)\r\n    " + first + "\r\n    " + bores + ")";
  assert.deepEqual(report, {
    revision: sha(text),
    file,
    diagnostics: [],
    type: {
      name: "$Coast", span: span(text, record), size: 512, alignment: 8,
      fields: [
        { name: "$first", span: span(text, first), size: 4, alignment: 4, offset: 0, readonly: false },
        { name: "$bores", span: span(text, bores), size: 8, alignment: 8, offset, readonly: true },
      ],
    },
  });
}

function run(args, status = 0, input) {
  const result = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, input, timeout: 120000 });
  if (result.error) throw result.error;
  assert.equal(result.status, status, result.stderr.toString());
  if (status !== 0) assert.equal(result.stdout.length, 0);
  return result.stdout;
}

function frame(method, params, id) {
  const body = JSON.stringify({ jsonrpc: "2.0", method, params, id });
  return "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body;
}

function replies(bytes) {
  const messages = [];
  while (bytes.length) {
    const end = bytes.indexOf("\r\n\r\n");
    assert.ok(end > 0);
    const length = Number(/^Content-Length: (\d+)$/im.exec(bytes.subarray(0, end).toString())?.[1]);
    assert.ok(length > 0 && end + 4 + length <= bytes.length);
    messages.push(JSON.parse(bytes.subarray(end + 4, end + 4 + length)));
    bytes = bytes.subarray(end + 4 + length);
  }
  return messages;
}

try {
  modules.forEach((name, index) => copyFileSync(process.argv[index + 2], join(work, name)));
  writeFileSync(join(work, "coast.watt"), source);
  writeFileSync(join(work, "bad.watt"), bad);
  run(["disk", "create", "work.disk", ...modules, "coast.watt", "bad.watt"]);
  const shell = ["run", "--shell", "--disk", "work.disk", "watt.wasm", "--"];
  const before = sha(readFileSync(join(work, "work.disk")));
  for (const prefix of [[], shell]) {
    const query = (...args) => JSON.parse(run([...prefix, "query", ...args]));
    checkCoast(query("coast.watt", "--type", "$Coast", "--format", "json"), "coast.watt", source, 472);
    const pair = query("coast.watt", "--type", "Pair").type;
    assert.equal(pair.size, 16);
    assert.equal(pair.alignment, 8);
    assert.equal(pair.fields[1].offset, 8);
    const failure = query("bad.watt", "--type", "Coast");
    assert.equal(failure.type, null);
    assert.deepEqual(failure.diagnostics.map(item => item.code), ["INVALID_SOURCE"]);
    assert.equal(query("coast.watt", "--symbol", "size").symbols[0].name, "size");
    for (const extra of [
      ["--type", "Unknown"], ["--type", "Count"], ["--type", "--stdin"],
      ["--type", "Coast", "--format", "source"], ["--type", "Coast", "--symbol", "size"],
      ["--type", "Coast", "--type", "Pair"],
    ]) run([...prefix, "query", "coast.watt", ...extra], 2);
    const view = JSON.parse(run([...prefix, "query", "coast.watt", "--type", "Coast", "--stdin"], 0, draft));
    checkCoast(view, "coast.watt", draft, 480);

    const uri = "untitled:coast.watt";
    const textDocument = { uri };
    const input = frame("initialize", {}, 0) +
      frame("textDocument/didOpen", { textDocument: { uri, version: 1, text: draft } }) +
      frame("watt/query", { textDocument, select: '(type "Coast")' }, 1) +
      frame("shutdown", {}, 2) + frame("exit");
    const lsp = replies(run([...prefix, "lsp"], 0, input));
    checkCoast(lsp.find(message => message.id === 1).result, uri, draft, 480);
  }
  assert.equal(sha(readFileSync(join(work, "work.disk"))), before);
  assert.equal(readFileSync(join(work, "coast.watt"), "utf8"), source);
  console.log("Record layouts, original spans, diagnostics and draft revisions agree on both hosts.");
} finally {
  rmSync(work, { recursive: true, force: true });
}
