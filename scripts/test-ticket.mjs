// Exercise two real stdio sessions on the disposable worktrees created by
// test-ticket.sh. Keep both live but stagger expensive compiler requests.
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";

const [, , ticket, first, second] = process.argv;
function connect(tree) {
  const child = spawn(ticket, ["serve", tree], { stdio: ["pipe", "pipe", "inherit"] });
  const done = once(child, "exit");
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let id = 0;
  function send(method, params, id) {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", method, params, id }) + "\n");
  }
  async function request(method, params) {
    send(method, params, ++id);
    const reply = JSON.parse((await lines.next()).value);
    assert.equal(reply.id, id);
    assert.equal(reply.error, undefined);
    return reply.result;
  }
  return {
    async start() {
      await request("initialize", {
        protocolVersion: "2025-11-25", capabilities: {},
        clientInfo: { name: "ticket-test", version: "1" },
      });
      send("notifications/initialized", {});
    },
    async call(name, args, fails = false) {
      const result = await request("tools/call", { name, arguments: args });
      assert.equal(result.isError, fails, result.content[0].text.slice(0, 200));
      return result.structuredContent;
    },
    async close() {
      child.stdin.end();
      const [code] = await done;
      assert.equal(code, 0);
    },
  };
}

// Exercise the C3-built editor from each WATTLE disk. A matching numeric
// handle must never grant a view of another instance's document.
function editor(tree) {
  const wasm = readFileSync(tree + "/target/ticket/files/editor.wasm");
  return new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports;
}
const left = editor(first);
const right = editor(second);
const leftBytes = Buffer.from(left.memory.buffer);
const rightBytes = Buffer.from(right.memory.buffer);
for (const guest of [left, right]) {
  const pos = guest.envelope(-2, 1);
  assert.equal(new Uint8Array(guest.memory.buffer)[pos], 1);
  const fragments = Buffer.from(guest.memory.buffer, pos + 1, 255).toString().split("\0");
  const reply = JSON.parse(fragments[0] + '"closed"' + fragments[1] + "7" + fragments[2]);
  assert.deepEqual(reply, { id: 7, jsonrpc: "2.0", error: { code: -32600, message: "closed" } });
}
const parser = editor(first);
const arena = Buffer.from(parser.memory.buffer);
const body = String.raw`{"params":{"contentChanges":[{"text":"old"},{"te\u0078t":"λ"}]}}`;
assert.equal(parser.decode(arena.write(body, 196608)), 2);
const startText = arena.readUInt32LE(12040);
assert.equal(JSON.parse(arena.toString("utf8", startText, startText + arena.readUInt32LE(12044))), "λ");
assert.throws(() => parser.decode(arena.write('{"x":[1,]}', 196608)), WebAssembly.RuntimeError);
// A full first page cannot hide a malformed edit in the following page.
leftBytes.fill(2, 65536, 131072);
assert.equal(left.change(0, 65536), 65536);
leftBytes[65536] = 3;
assert.equal(left.change(65536, 2), -1);
assert.equal(right.change(0, 0), 0);
const openSize = rightBytes.write("textDocument/didOpen", 65536);
assert.equal(right.request(openSize, 5, 0, 0n, 0), -8);
assert.equal(right.request(openSize, 7, 0, 1n, 0), 4);
const prefix = left.reserve(0, 3, 5, 1n);
const peer = right.reserve(0, 3, 5, 1n);
assert.equal(prefix, peer);
const doc = left.reserve(0, 4, 4, 2n);
leftBytes.write("keep", leftBytes.readUInt32LE(doc));
rightBytes.write("other", rightBytes.readUInt32LE(peer));
leftBytes.write("🎵\n", leftBytes.readUInt32LE(prefix));
assert.equal(left.position(prefix, 3), 0n);
assert.equal(left.position(prefix, 4), 2n);
assert.equal(left.position(prefix, 5), 1n << 32n);
assert.equal(right.position(peer, 5), 5n);
const count = left.item(7, prefix, 0, 4, -1, 0, 0);
const symbol = JSON.parse(leftBytes.toString("utf8", 65536, 65536 + count).replace("\x01", '"music"'));
assert.equal(symbol.kind, 12);
assert.equal(symbol.name, "music");
assert.deepEqual(symbol.range.end, { character: 2, line: 0 });
assert.deepEqual(symbol.selectionRange, symbol.range);
leftBytes.write("one", leftBytes.readUInt32LE(prefix) + 5);
rightBytes.write("two", rightBytes.readUInt32LE(peer) + 5);
leftBytes.write("name", leftBytes.readUInt32LE(doc) + 4);
assert.equal(left.reserve(prefix, 3, 8388608, 3n), -2);
left.close(prefix);
leftBytes.write("name", 65536);
assert.equal(left.lookup(4, 0), doc);
rightBytes.write("name", 65536);
assert.equal(right.lookup(4, 0), 0);
rightBytes.write("two", 65536);
assert.equal(right.lookup(3, 0), peer);
const start = leftBytes.readUInt32LE(doc);
assert.equal(leftBytes.toString("utf8", start, start + 4), "keep");
assert.equal(rightBytes.toString("utf8", start, start + 5), "other");
assert.throws(() => left.close(prefix), WebAssembly.RuntimeError);
// Move LF and multibyte scalars across every alignment of the word scan.
// JS string lengths count UTF-16 units independently of the editor.
for (let padding = 0; padding < 8; padding++) {
  const text = "a".repeat(16 + padding) + "\r\nβ🎵λ\n" + "z".repeat(17);
  const bytes = Buffer.byteLength(text);
  const slot = left.reserve(0, 0, bytes, 1n);
  leftBytes.write(text, leftBytes.readUInt32LE(slot));
  let line = 0n;
  let column = 0n;
  const expected = [];
  for (const scalar of text) {
    for (let i = 0; i < Buffer.byteLength(scalar); i++) expected.push((line << 32n) | column);
    if (scalar === "\n") {
      line++;
      column = 0n;
    } else column += BigInt(scalar.length);
  }
  expected.push((line << 32n) | column);
  for (let at = bytes; at >= 0; at--) assert.equal(left.position(slot, at), expected[at]);
  left.close(slot);
}
console.log("PASS isolated WATTLE editor records and compaction");

// Ask the ticket's source module for a signature through its actual shell.
const uri = "untitled:ticket";
const text = "(module\n ;; Double λ.\n (func $twice (param $x i32) (result i32) local.get $x local.get $x i32.add))";
const input = [
  { id: 1, method: "initialize" },
  { method: "textDocument/didOpen", params: { textDocument: { uri, text, version: 1 } } },
  { id: 2, method: "textDocument/hover", params: { textDocument: { uri }, position: { line: 2, character: 9 } } },
].map(request => {
  const body = JSON.stringify(request);
  return "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body;
}).join("");
const session = spawnSync(process.env.WATT, [
  "run", "--shell", "--disk", first + "/target/ticket", "watt.wasm", "--", "lsp",
], { input, encoding: "utf8" });
assert.equal(session.status, 0, session.stderr);
const response = JSON.parse(session.stdout.slice(session.stdout.lastIndexOf("\r\n\r\n") + 4));
assert.deepEqual(response, { id: 2, jsonrpc: "2.0", result: { contents: {
  kind: "plaintext", value: 'twice [("x", "i32")] -> ["i32"]\nDouble λ.',
} } });

const a = connect(first);
const b = connect(second);
try {
  await Promise.all([a.start(), b.start()]);
  const path = "square.watt";
  const original = await a.call("read_source", { path });
  const other = await b.call("read_source", { path });
  assert.equal(other.text, original.text);
  const { revision } = await a.call("list_files", {});
  const text = original.text + "\n;; ticket A only\n";
  const { preview } = await a.call("preview_edit", { path, revision, text });
  assert.ok(preview);
  await b.call("apply_edit", { preview }, true);
  await a.call("apply_edit", { preview });
  assert.equal((await a.call("read_source", { path })).text, text);
  assert.deepEqual(await b.call("read_source", { path }), other);
  const result = await a.call("test", { path, compiler: "compiler.watt" });
  assert.equal(result.exitStatus, 0, result.stderr);
  console.log("PASS concurrent MCP ticket sessions and private compiler");
} finally {
  await Promise.all([a.close(), b.close()]);
}
