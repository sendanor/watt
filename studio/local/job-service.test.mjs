import { test } from "node:test";
import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { initialize, listener, openState } from "./server.mjs";
import { supervisedAdapter } from "./supervisor.mjs";

const tool = "fixture_local_job";

// Wire names belong to this test adapter. The ordinary local service and
// Sites know nothing about this envelope.
function select(path, data) {
  const operation = path === "/api/studio"
    ? data.action === tool && data.operation
    : data.method === "tools/call" && data.params?.name === tool && data.params.arguments;
  if (!operation || typeof operation !== "object" || Array.isArray(operation)) return null;
  const field = operation.kind === "start" ? "revision" : "jobId";
  return Object.keys(operation).length === 2 && Object.hasOwn(operation, field) ? operation : null;
}

async function fixture(t, jobAdapter) {
  const root = mkdtempSync(join(tmpdir(), "watt-job-ingress-"));
  const statePath = join(root, "state");
  const ownerToken = initialize(statePath);
  const state = openState(statePath);
  const owned = jobAdapter && supervisedAdapter(jobAdapter);
  const server = listener({ ...state, modules: {}, publicRoot: root, jobAdapter: owned });
  t.after(async () => {
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    if (owned) assert.equal(await owned.shutdown(), true);
    state.database.close();
    rmSync(root, { force: true, recursive: true });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
  const send = async (path, body, headers = {}, method = "POST") => {
    const response = await fetch(origin + path, {
      method,
      headers: { Origin: origin, "Content-Type": "application/json", Connection: "close", ...headers },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: response.status, headers: response.headers, body: await response.json() };
  };
  async function session() {
    const signed = await send("/api/local/sign-in", { token: ownerToken });
    assert.equal(signed.status, 200);
    const cookie = signed.headers.get("set-cookie").split(";")[0];
    const verified = await send("/api/local/session", undefined, { Cookie: cookie }, "GET");
    assert.equal(verified.status, 200);
    return { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": verified.body.profile };
  }
  const browser = await session();
  const ui = (body, headers = browser) => send("/api/studio", body, headers);
  async function grant(writable) {
    const response = await ui({ action: "connect", label: "Local job fixture", writable });
    assert.equal(response.status, 200);
    return response.body;
  }
  const rpc = (params, key, headers = {}) => send("/api/mcp", {
    jsonrpc: "2.0", id: 1, method: "tools/call", params,
  }, { Authorization: "Bearer " + key.token, ...headers });
  return { ui, rpc, session, grant, send, browser, owned };
}

test("loopback fixture jobs use the initiating session or grant and current snapshot", { timeout: 10000 }, async t => {
  const launched = new Map();
  const stopped = [];
  const adapter = {
    select,
    async start(scope, request, revision) {
      // Both rejected attempts are inside the trusted fixture adapter. The
      // ingress only allows the actual request in a read-only admission.
      const options = { revision, writesWorkspace: true, stopAndReap: () => true };
      assert.equal(await scope.start(request, options), null);
      options.writesWorkspace = false;
      assert.equal(await scope.start(new Request(request), options), null);
      let verified = false;
      const job = await scope.start(request, { ...options, canPublish: () => verified, stopAndReap: jobId => {
        stopped.push(jobId);
        return true;
      } });
      if (!job) return null;
      assert.equal(await scope.start(request, options), null);
      launched.set(job.jobId, {
        snapshot: job.snapshot,
        complete() { verified = true; return job.completeResult("42"); },
      });
      return job;
    },
  };
  const { ui, rpc, session, grant, send, browser } = await fixture(t, adapter);
  const uiJob = (operation, headers) => ui({ action: tool, operation }, headers);
  const mcpJob = (operation, key, headers) => rpc({ name: tool, arguments: operation }, key, headers);
  const start = revision => ({ kind: "start", revision });
  const status = jobId => ({ kind: "status", jobId });
  const cancel = jobId => ({ kind: "cancel", jobId });
  const foreign = { "oai-authenticated-user-id": "foreign", "x-forwarded-user": "foreign" };
  const read = await grant(false);
  const writable = await grant(true);

  assert.equal((await uiJob(start(0), foreign)).status, 401);
  assert.equal((await uiJob(start(0), { ...browser, "X-Watt-Profile": "foreign" })).status, 404);
  assert.equal((await uiJob(start(0), { ...browser, Origin: "https://foreign.invalid" })).status, 404);
  const forged = await mcpJob(start(0), { token: "fake" }, { ...browser, ...foreign });
  assert.equal(forged.body.error.code, -32001);
  assert.equal(launched.size, 0);

  const first = await uiJob(start(0));
  assert.equal(first.status, 200);
  assert.equal(first.body.status, "pending");
  const uiId = first.body.jobId;
  assert.match(uiId, /^[0-9a-f]{64}$/);
  assert.equal((await uiJob(status(uiId), await session())).status, 404);
  assert.equal((await mcpJob(cancel(uiId), writable)).body.error.code, -32001);

  const second = await mcpJob(start(0), read, { ...browser, ...foreign });
  const mcpId = second.body.result.structuredContent.jobId;
  assert.notEqual(mcpId, uiId);
  assert.equal((await uiJob(cancel(mcpId))).status, 404);
  assert.equal((await mcpJob(status(mcpId), writable)).body.error.code, -32001);
  assert.equal((await mcpJob(cancel(mcpId), writable)).body.error.code, -32001);
  const pending = await mcpJob(status(mcpId), read);
  assert.equal(pending.body.result.structuredContent.status, "pending");

  const cancelled = await uiJob(cancel(uiId));
  assert.deepEqual(cancelled.body, { jobId: uiId, status: "cancelled" });
  assert.deepEqual((await uiJob(cancel(uiId))).body, cancelled.body);
  const result = await launched.get(mcpId).complete();
  assert.deepEqual(result, { jobId: mcpId, status: "succeeded", revision: 0, output: "42" });
  assert.deepEqual((await mcpJob(cancel(mcpId), read)).body.result.structuredContent, result);
  assert.deepEqual(stopped, [uiId]);

  assert.equal((await ui({ action: "workspace" })).body.revision, 0);
  assert.equal((await ui({ action: "write_source", path: "saved.wat", revision: 0, source: "(module)" })).body.revision, 1);
  assert.equal((await uiJob(start(0))).status, 404);
  assert.equal(launched.size, 2);
  const third = await mcpJob(start(1), writable);
  const latest = third.body.result.structuredContent.jobId;
  assert.equal(launched.get(latest).snapshot.revision, 1);
  assert.notEqual(launched.get(latest).snapshot.identity, launched.get(mcpId).snapshot.identity);
  assert.equal((await mcpJob(cancel(latest), writable)).body.result.structuredContent.status, "cancelled");

  assert.equal((await ui({ action: "disconnect", id: read.id })).body.connected, false);
  assert.equal((await mcpJob(status(mcpId), read)).body.error.code, -32001);
  assert.equal((await mcpJob(cancel(mcpId), read)).body.error.code, -32001);
  assert.deepEqual((await ui({ action: "workspace" })).body.artifacts, {});
  const unknownEndpoint = await send("/api/local/jobs", { action: tool, operation: start(1) }, browser);
  assert.equal(unknownEndpoint.status, 404);
});

test("loopback shutdown fences starts and keeps both callers on one terminal receipt per job", {
  timeout: 10000,
}, async t => {
  const reaping = Promise.withResolvers();
  const stopped = [];
  const { ui, rpc, grant, owned } = await fixture(t, {
    select,
    start(scope, request, revision) {
      return scope.start(request, { revision, writesWorkspace: false, stopAndReap(id) {
        stopped.push(id);
        return reaping.promise;
      } });
    },
  });
  const reader = await grant(false);
  const editor = operation => ui({ action: tool, operation });
  const mcp = operation => rpc({ name: tool, arguments: operation }, reader);
  const start = { kind: "start", revision: 0 };
  const editorId = (await editor(start)).body.jobId;
  const mcpId = (await mcp(start)).body.result.structuredContent.jobId;
  const draining = owned.shutdown();
  try {
    assert.equal(owned.shutdown(), draining);
    assert.equal((await editor(start)).status, 404);
    assert.equal((await mcp(start)).body.error.code, -32001);
    assert.equal((await editor({ kind: "status", jobId: editorId })).body.status, "cancelling");
    const waiting = await mcp({ kind: "status", jobId: mcpId });
    assert.equal(waiting.body.result.structuredContent.status, "cancelling");
  } finally {
    reaping.resolve(true);
  }
  assert.equal(await draining, true);
  assert.deepEqual((await editor({ kind: "cancel", jobId: editorId })).body,
    { jobId: editorId, status: "cancelled" });
  assert.deepEqual((await mcp({ kind: "cancel", jobId: mcpId })).body.result.structuredContent,
    { jobId: mcpId, status: "cancelled" });
  assert.deepEqual(stopped.sort(), [editorId, mcpId].sort());
  assert.equal((await ui({ action: "workspace" })).body.revision, 0);
});

test("ordinary local listeners do not recognize fixture job operations", { timeout: 10000 }, async t => {
  const { ui, rpc, grant } = await fixture(t);
  const operation = { kind: "start", revision: 0 };
  assert.equal((await ui({ action: tool, operation })).status, 400);
  const response = await rpc({ name: tool, arguments: operation }, await grant(false));
  assert.equal(response.body.error.code, -32602);
});


const executable = process.env.WATT_NATIVE_TEST_EXECUTABLE;
const sha256 = process.env.WATT_NATIVE_TEST_SHA256;
test("one operator-pinned closed native result crosses both local fixture ingresses", {
  skip: !executable && !sha256 && "Set WATT_NATIVE_TEST_EXECUTABLE and WATT_NATIVE_TEST_SHA256",
  timeout: 10000,
}, async t => {
  const { createNativeRunner } = await import("./native.mjs");
  const scratch = mkdtempSync(join(tmpdir(), "watt-job-ingress-native-"));
  t.after(() => rmSync(scratch, { force: true, recursive: true }));
  const run = createNativeRunner({ executable, sha256, scratch, inputBytes: 64, timeoutMs: 2000, outputBytes: 4096 });
  const wasm = Buffer.from("0061736d010000000105016000017f03020100070801046d61696e00000a06010400412a0b", "hex");
  const admitted = new Map();
  const { ui, rpc, grant } = await fixture(t, {
    select,
    async start(scope, request, revision) {
      const job = await run(scope, request, revision, wasm);
      if (job) admitted.set(job.jobId, job);
      return job;
    },
  });
  const read = await grant(false);
  const operation = { kind: "start", revision: 0 };
  const editor = await ui({ action: tool, operation });
  const mcp = await rpc({ name: tool, arguments: operation }, read);
  assert.equal(editor.status, 200);
  assert.equal(mcp.body.result.isError, false);
  const editorId = editor.body.jobId;
  const mcpId = mcp.body.result.structuredContent.jobId;
  assert.notEqual(editorId, mcpId);

  for (const id of [editorId, mcpId]) {
    const job = admitted.get(id);
    const closed = await job.closed;
    assert.deepEqual(closed, { confirmed: true, pid: job.pid, code: 0, signal: null });
    assert.deepEqual(await job.result, { jobId: id, status: "succeeded", revision: 0, output: "42\n" });
  }
  assert.deepEqual((await ui({ action: tool, operation: { kind: "status", jobId: editorId } })).body,
    await admitted.get(editorId).result);
  const status = await rpc({ name: tool, arguments: { kind: "status", jobId: mcpId } }, read);
  assert.deepEqual(status.body.result.structuredContent, await admitted.get(mcpId).result);
  const denied = await rpc({ name: "write_source", arguments: { path: "denied.wat", revision: 0, source: "(module)" } }, read);
  assert.equal(denied.body.error.code, -32003);
  const workspace = await ui({ action: "workspace" });
  assert.equal(workspace.body.revision, 0);
  assert.deepEqual(workspace.body.artifacts, {});
  assert.deepEqual(readdirSync(scratch), []);
});
