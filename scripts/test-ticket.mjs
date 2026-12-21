// Exercise two real stdio sessions on the disposable worktrees created by
// test-ticket.sh. Keep both live but stagger expensive compiler requests.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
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
