// Run through the same authenticated Worker entry point as the editor.
// A scripted provider keeps even the rejection paths entirely offline.
import assert from "node:assert/strict";
import { test } from "node:test";

const key = "sk-" + "fixture-".repeat(4);
const model = "fixture-responses";
const reply = (text) => ({
  type: "message",
  role: "assistant",
  content: [{ type: "output_text", text }],
});
const readFile = (path) => ({
  type: "function_call",
  call_id: "read-fixture",
  name: "read_source",
  arguments: JSON.stringify({ path }),
});

function provider(t, respond) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    const body = JSON.parse(options.body);
    calls.push({ url, options, body });
    const output = await respond(calls.length);
    return output instanceof Response
      ? output
      : Response.json({ status: "completed", output });
  });
  return calls;
}

export function assistantQA({ post, rpc, env }) {
  const act = (user, action, fields = {}) => post({ action, ...fields }, user);
  async function configure(t, user) {
    // All Studio tests share one in-memory database. Remove our synthetic
    // profile even on assertion failure before another suite inspects it.
    t.after(async () => {
      assert.equal((await act(user, "erase", { confirm: "ERASE" })).erased, true);
    });
    const result = await act(user, "configure", { key, model, accepted: true });
    assert.equal(result.configured, true);
  }
  const send = (user, id, message, fields = {}) =>
    act(user, "assistant_send", { id, revision: 0, message, ...fields });
  const list = async user => (await act(user, "assistant_list")).threads;

  test("assistant QA: rejected credentials cannot become a conversation title", async t => {
    const user = "assistant-qa-input";
    await configure(t, user);
    const calls = provider(t, () => [reply("Unexpected")]);
    const id = crypto.randomUUID();
    const result = await send(user, id, "Check " + key);
    assert.ok(result.error);
    assert.equal(calls.length, 0);
    const threads = await list(user);
    const opened = await act(user, "assistant_open", { id });
    assert.ok(!JSON.stringify({ result, threads, opened }).includes(key));
    assert.deepEqual(threads, []);
  });

  test("assistant QA: a rejected first turn leaves no empty thread or obsolete title", async t => {
    const user = "assistant-qa-retry";
    await configure(t, user);
    const calls = provider(t, n => n === 1
      ? Response.json({ error: "provider detail" }, { status: 429 })
      : [reply("Ready")]);
    const id = crypto.randomUUID();
    const rejected = await send(user, id, "Unsent request");
    assert.ok(rejected.error);
    assert.doesNotMatch(rejected.error, /provider detail/);
    const afterFailure = await list(user);
    const retried = await send(user, id, "Revised request");
    assert.equal(retried.revision, 1);
    assert.equal(calls.length, 2);
    assert.doesNotMatch(JSON.stringify(calls[1].body), /Unsent request/);
    assert.deepEqual(afterFailure, []);
    assert.equal(retried.title, "Revised request");
  });

  test("assistant QA: tool access expires after the turn and raw source stays out of history", async t => {
    const user = "assistant-qa-tool", id = crypto.randomUUID();
    await configure(t, user);
    const path = "chosen.watt";
    const source = ";; Selected fixture 248\n(module)";
    const { revision } = await act(user, "write_source", { path, source, revision: 0 });
    const calls = provider(t, n => n === 1
      ? [readFile(path)] : [reply(n === 2 ? "It is a module." : "Yes.")]);
    const first = await send(user, id, "Explain this.", { diskRevision: revision, files: [path] });
    assert.equal(first.revision, 1, first.error);
    const next = await send(user, id, "Are you sure?", { revision: 1 });
    assert.equal(next.revision, 2, next.error);
    assert.equal(calls.length, 3);
    for (const { url, options, body } of calls) {
      assert.equal(url, "https://api.openai.com/v1/responses");
      assert.equal(options.headers.Authorization, "Bearer " + key);
      assert.equal(options.redirect, "error");
      assert.equal(body.model, model);
      assert.equal(body.store, false);
      assert.equal(body.parallel_tool_calls, false);
      assert.ok(!JSON.stringify(body).includes(key));
    }
    const [start, follow, again] = calls.map(call => call.body);
    assert.deepEqual(start.tools.map(tool => tool.name), ["read_source"]);
    assert.doesNotMatch(JSON.stringify(start), /Selected fixture 248/);
    assert.equal(follow.input.at(-1).call_id, "read-fixture");
    assert.equal(follow.input.at(-1).output, source);
    assert.deepEqual(again.tools, []);
    assert.match(JSON.stringify(again.input), /It is a module/);
    const history = await act(user, "assistant_open", { id });
    assert.deepEqual(history.messages, next.messages);
    assert.doesNotMatch(JSON.stringify([first, next, history, again]), /Selected fixture 248|read-fixture/);
    assert.equal((await act(user, "workspace")).revision, revision);
  });

  test("assistant QA: two owners can independently use and erase the same thread ID", async t => {
    const id = crypto.randomUUID(), a = "assistant-qa-a", b = "assistant-qa-b";
    await configure(t, a);
    await configure(t, b);
    const calls = provider(t, n => [reply("Answer " + n)]);
    const first = await send(a, id, "Only Alice");
    assert.equal(first.revision, 1, first.error);
    assert.ok((await act(b, "assistant_open", { id })).error);
    assert.deepEqual(await list(b), []);
    const other = await send(b, id, "Only Bob");
    assert.equal(other.revision, 1, other.error);
    assert.ok((await send(b, id, "Obsolete", { revision: 0 })).error);
    assert.equal(calls.length, 2);
    assert.doesNotMatch(JSON.stringify(calls[1].body), /Only Alice|Answer 1/);
    assert.equal((await act(a, "erase", { confirm: "ERASE" })).erased, true);
    assert.deepEqual(await list(a), []);
    assert.deepEqual((await act(b, "assistant_open", { id })).messages, other.messages);
    for (const action of ["assistant_list", "assistant_open", "assistant_delete", "assistant_send"]) {
      assert.ok((await rpc("tools/call", { name: action, arguments: { id } }, b)).error);
    }
    assert.equal(calls.length, 2);
  });

  test("assistant QA: a late answer cannot restore a deleted conversation", async t => {
    const user = "assistant-qa-late", id = crypto.randomUUID();
    await configure(t, user);
    let concurrent, deletion;
    const calls = provider(t, async n => {
      if (n === 2) {
        concurrent = await send(user, id, "Second tab", { revision: 1 });
        deletion = await act(user, "assistant_delete", { id });
      }
      return [reply("Answer " + n)];
    });
    const first = await send(user, id, "Start a thread");
    assert.equal(first.revision, 1, first.error);
    const late = await send(user, id, "Follow up", { revision: 1 });
    assert.ok(concurrent.error);
    assert.equal(deletion.deleted, true);
    assert.ok(late.error);
    assert.equal(calls.length, 2);
    assert.deepEqual(await list(user), []);
    assert.ok((await act(user, "assistant_open", { id })).error);
  });

  for (const change of ["forget", "write_source"]) {
    test("assistant QA: " + change + " during a tool call stops the next request", async t => {
      const user = "assistant-qa-" + change, id = crypto.randomUUID();
      await configure(t, user);
      const path = "chosen.watt";
      const { revision } = await act(user, "write_source", {
        path, source: "(module ;; original\n)", revision: 0,
      });
      let edited;
      const calls = provider(t, async () => {
        edited = await act(user, change, { path, revision, source: "(module ;; newer\n)" });
        return [readFile(path)];
      });
      const result = await send(user, id, "Review", { files: [path], diskRevision: revision });
      assert.equal(edited.error, undefined);
      assert.ok(result.error);
      assert.equal(calls.length, 1);
      assert.doesNotMatch(JSON.stringify(calls[0].body), /original|newer/);
    });
  }

  test("assistant QA: an unselected source is never sent when requested by the provider", async t => {
    const user = "assistant-qa-selection", id = crypto.randomUUID();
    await configure(t, user);
    const calls = provider(t, () => [readFile("add.watt")]);
    const result = await send(user, id, "Review", { files: ["main.watt"], diskRevision: 0 });
    assert.ok(result.error);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].body.tools[0].parameters.properties.path.enum, ["main.watt"]);
    assert.doesNotMatch(JSON.stringify(calls[0].body), /add.watt|i32.add/);
  });

  test("assistant QA: malformed provider text cannot overwrite an existing conversation", async t => {
    const user = "assistant-qa-malformed", id = crypto.randomUUID();
    await configure(t, user);
    const calls = provider(t, n => [reply(n === 1 ? "Original answer" : { invalid: true })]);
    const before = await send(user, id, "Original question");
    assert.equal(before.revision, 1, before.error);
    const failed = await send(user, id, "Follow up", { revision: 1 });
    assert.ok(failed.error);
    assert.equal(calls.length, 2);
    const reopened = await act(user, "assistant_open", { id });
    assert.equal(reopened.revision, before.revision);
    assert.deepEqual(reopened.messages, before.messages);
  });
  test("assistant QA: deployment quotas allow three reads and still count every request", async t => {
    const user = "assistant-qa-quotas", id = crypto.randomUUID();
    await configure(t, user);
    env.WATT_STUDIO_ASSISTANT_READS = "3";
    env.WATT_STUDIO_AI_USER_PER_MINUTE = "4";
    env.WATT_STUDIO_ASSISTANT_OUTPUT_TOKENS = "4096";
    t.after(() => {
      delete env.WATT_STUDIO_ASSISTANT_READS;
      delete env.WATT_STUDIO_AI_USER_PER_MINUTE;
      delete env.WATT_STUDIO_ASSISTANT_OUTPUT_TOKENS;
    });
    const extra = "chosen.watt";
    const { revision } = await act(user, "write_source", { path: extra, source: "(module)", revision: 0 });
    const files = ["main.watt", "add.watt", extra];
    const calls = provider(t, n => n <= files.length ? [
      { type: "reasoning", encrypted_content: "reasoning-fixture-" + n },
      { ...readFile(files[n - 1]), call_id: "read-fixture-" + n },
    ] : [reply("Read all three.")]);
    assert.equal((await act(user, "assistant_list")).readLimit, 3);
    const result = await send(user, id, "Read these files.", { files, diskRevision: revision });
    assert.equal(result.revision, 1, result.error);
    assert.equal(calls.length, 4);
    assert.deepEqual(calls[0].body.include, ["reasoning.encrypted_content"]);
    assert.equal(calls[0].body.max_output_tokens, 4096);
    assert.equal(calls[3].body.input.at(-3).encrypted_content, "reasoning-fixture-3");
    assert.doesNotMatch(JSON.stringify(result), /reasoning-fixture|read-fixture/);
    const exhausted = await send(user, id, "One more.", { revision: 1 });
    assert.match(exhausted.error, /AI command limit/);
    assert.equal(calls.length, 4);
  });

}
