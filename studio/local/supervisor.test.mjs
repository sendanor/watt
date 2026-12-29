import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { localSupervisor, supervisedAdapter } from "./supervisor.mjs";
import { nativeJob } from "./job.mjs";
import { localJobs } from "./jobs.mjs";
import { d1, openDatabase } from "./database.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { digest, issue } from "../site/worker/access.mjs";
import { commit, snapshot } from "../site/worker/disk.mjs";

const origin = "http://127.0.0.1:8787";
const leaf = {
  executable: process.execPath,
  args: [fileURLToPath(new URL("./fixtures/native-wait.mjs", import.meta.url))],
  ticket: 1, timeoutMs: 4000, outputBytes: 64,
  inspect: (out, err) => out.toString() === "42" && err.toString() === "OK",
};

// This fixture never listens on a port. Use the actual local credentials,
// migrations, workspace commit and transaction adapter.
async function fixture(t, writable = true) {
  const database = openDatabase(":memory:", fileURLToPath(new URL("../site/drizzle/", import.meta.url)));
  const DB = d1(database);
  const token = initOwner(database);
  const auth = localAuth(database);
  const owner = database.prepare("SELECT id FROM watt_local_owner").get().id;
  const jobs = localJobs({ origin, auth, database, env: { DB } });
  const launched = [];
  t.after(async () => {
    try { await Promise.all(launched.map(([request, id]) => jobs.cancel(request, id))); }
    finally { database.close(); }
  });

  const disconnect = new AbortController();
  const ui = new Request(origin + "/api/studio", {
    method: "POST", signal: disconnect.signal,
    headers: { Host: new URL(origin).host, Origin: origin,
      Cookie: auth.login(token, origin).cookie.split(";")[0],
      "X-Watt-Studio": "1", "X-Watt-Profile": await digest("profile:" + owner) },
  });
  const key = await issue(DB, owner, origin + "/api/mcp", "Supervisor fixture", writable);
  const mcp = new Request(origin + "/api/mcp", {
    method: "POST", headers: { Host: new URL(origin).host, Authorization: "Bearer " + key.token },
  });
  const existing = await snapshot(DB, owner);
  existing.artifacts = { "kept.wasm": "AGFzbQEAAAA=" };
  await commit(DB, owner, existing);
  const rows = () => [
    database.prepare("SELECT * FROM disks ORDER BY owner").all(),
    database.prepare("SELECT * FROM disk_parts ORDER BY owner,path").all(),
  ];
  async function publish(gate) {
    const writer = { ...DB, batch: statements => DB.batch(statements, gate.signal, gate.publish) };
    const disk = await snapshot(writer, owner);
    disk.files["approved.wat"] = "(module)";
    disk.artifacts = { "approved.wasm": "AGFzbQEAAAA=" };
    return commit(writer, owner, disk);
  }
  async function start(request, options) {
    const job = await localSupervisor({ ...leaf, ...options })(jobs, request, 1);
    launched.push([request, job.jobId]);
    return job;
  }
  const revoke = () => database.prepare("DELETE FROM grants WHERE id=?").run(key.id);
  const replaceHead = () => database.prepare(
    "UPDATE disks SET files=json_set(files,'$.stamp',?) WHERE owner=?",
  ).run("different-snapshot", owner);
  return { jobs, start, ui, mcp, rows, publish, disconnect, revoke, replaceHead, read: () => snapshot(DB, owner) };
}

async function stopped(t, job, expected) {
  // A stop receipt must never win the race with actual OS teardown.
  const first = await Promise.race([job.closed, job.result]);
  assert.equal(first.confirmed, true);
  assert.equal(first.pid, job.pid);
  if (job.pid !== null) {
    assert(first.signal || first.code !== 0);
    if (process.platform !== "win32") assert.throws(() => process.kill(job.pid, 0), { code: "ESRCH" });
  }
  const receipt = await job.result;
  assert.deepEqual(receipt, { jobId: job.jobId, ...expected });
  assert.equal(job.signal.aborted, true);
  assert.equal(await job.ready, false);
  t.diagnostic(JSON.stringify({ ...first, ...expected }));
  return receipt;
}

test("cancel one blocked leaf, expire the other and commit only a fresh verified job", async t => {
  const { jobs, start, ui, mcp, rows, publish, read } = await fixture(t);
  const before = rows();
  const one = await start(ui);
  assert.equal(await one.progress, true);
  const gate = await jobs.publication(ui, one.jobId);
  await assert.rejects(publish(gate), /Native result is not ready/);
  const two = await start(mcp, { timeoutMs: 1000 });
  assert.equal(await two.progress, true);
  assert.notEqual(one.pid, two.pid);
  const late = await jobs.publication(mcp, two.jobId);
  assert.equal(await jobs.cancel(ui, two.jobId), null);
  const first = stopped(t, one, { status: "cancelled" });
  const a = jobs.cancel(ui, one.jobId);
  const b = jobs.cancel(ui, one.jobId);
  assert.equal(await a, await first);
  assert.equal(await b, await first);
  assert.equal(await jobs.cancel(ui, one.jobId), await first);
  assert.equal((await jobs.status(mcp, two.jobId)).status, "pending");
  if (process.platform !== "win32") assert.equal(process.kill(two.pid, 0), true);
  await assert.rejects(publish(gate), { name: "AbortError" });
  assert.deepEqual(rows(), before);
  const expired = await stopped(t, two, { status: "failed", reason: "deadline_exceeded" });
  assert.equal(await jobs.cancel(mcp, two.jobId), expired);
  await assert.rejects(publish(late), { name: "AbortError" });
  assert.deepEqual(rows(), before);

  const fresh = await start(mcp, { ticket: 2, outputBytes: 4 });
  assert.equal(await fresh.ready, true);
  assert.deepEqual(await fresh.closed, { confirmed: true, pid: fresh.pid, code: 0, signal: null });
  const approved = await jobs.publication(mcp, fresh.jobId);
  assert.deepEqual(await publish(approved), { revision: 2 });
  const success = await fresh.result;
  assert.deepEqual(success, { jobId: fresh.jobId, status: "succeeded", revision: 2 });
  assert.equal(await jobs.cancel(mcp, fresh.jobId), success);
  const after = rows();
  await assert.rejects(publish(approved), /already finished/);
  assert.deepEqual(rows(), after);
  assert.deepEqual((await read()).artifacts, { "approved.wasm": "AGFzbQEAAAA=" });
});

test("disconnect before and during a blocking call cannot publish", async t => {
  const { start, ui, rows, disconnect } = await fixture(t);
  const before = rows();
  const live = await start(ui);
  assert.equal(await live.progress, true);
  const done = stopped(t, live, { status: "cancelled" });
  disconnect.abort();
  await done;
  const early = await start(ui);
  assert.equal(early.pid, null);
  await stopped(t, early, { status: "cancelled" });
  assert.deepEqual(rows(), before);
});

test("the leaf is fixed before authorization and a late cancellation fences a verified result", async t => {
  const { jobs, ui, rows, publish } = await fixture(t);
  const before = rows();
  const start = localSupervisor({ ...leaf, ticket: 2 });
  assert.equal(await start(jobs, ui, 9), null);
  await assert.rejects(jobs.start(ui, { revision: 1, writesWorkspace: true, stopAndReap: () => true }),
    /Missing native publication guard/);
  const request = new Request(ui, { body: JSON.stringify({
    executable: "missing", args: [], ticket: 1, timeoutMs: 1, grants: { HOME: "unexpected" },
  }) });
  const job = await start(jobs, request, 1);
  assert.equal(await job.ready, true);
  assert.equal(request.bodyUsed, false);
  const gate = await jobs.publication(ui, job.jobId);
  const cancellation = await jobs.cancel(ui, job.jobId);
  assert.deepEqual(cancellation, { jobId: job.jobId, status: "cancelled" });
  assert.equal(await job.result, cancellation);
  await assert.rejects(publish(gate), { name: "AbortError" });
  assert.deepEqual(rows(), before);
});

test("limit both streams and reject invalid results, process errors and failed launches", async t => {
  const { jobs, start, mcp, rows, publish } = await fixture(t);
  const before = rows();
  for (const [options, reason] of [
    [{ ticket: 2, outputBytes: 3 }, "output_limit"],
    [{ ticket: 3 }, "invalid_result"],
    [{ ticket: 4 }, "native_failed"],
    [{ executable: leaf.args[0] + ".missing" }, "native_failed"],
  ]) {
    const job = await start(mcp, options);
    const first = await Promise.race([job.closed, job.result]);
    assert.equal(first.confirmed, true);
    assert.deepEqual(await job.result, { jobId: job.jobId, status: "failed", reason });
    assert.equal(await job.ready, false);
    await assert.rejects(publish(await jobs.publication(mcp, job.jobId)), { name: "AbortError" });
    assert.deepEqual(rows(), before);
  }
});

test("a confirmed exit awaiting commit still obeys the absolute deadline", async t => {
  const { start, jobs, ui, publish, rows } = await fixture(t);
  const before = rows();
  const job = await start(ui, { ticket: 2, timeoutMs: 600 });
  const gate = await jobs.publication(ui, job.jobId);
  assert.equal(await job.ready, true);
  assert.equal((await job.closed).code, 0);
  assert.deepEqual(await job.result, { jobId: job.jobId, status: "failed", reason: "deadline_exceeded" });
  await assert.rejects(publish(gate), { name: "AbortError" });
  assert.deepEqual(rows(), before);
});

test("missing guards fail closed and teardown errors take precedence", async () => {
  for (const overrides of [{ timeoutMs: 0 }, { outputBytes: -1 }, { ticket: 256 }, { executable: "relative" }])
    assert.throws(() => localSupervisor({ ...leaf, ...overrides }), /Invalid native/);
  assert.throws(() => nativeJob("unchecked"), /Missing native/);
  let stops = 0;
  const job = nativeJob("failed", () => { stops++; return false; });
  assert.throws(() => job.publishWorkspace(0, () => assert.fail()), /not ready/);
  const result = job.fail("deadline_exceeded");
  assert.equal(job.cancel(), result);
  assert.equal(job.fail("native_failed"), result);
  assert.deepEqual(await result, { jobId: "failed", status: "failed", reason: "teardown_unconfirmed" });
  assert.equal(stops, 1);
});

test("a read-only MCP native result succeeds after worker exit without publishing", async t => {
  const { jobs, start, ui, mcp, rows } = await fixture(t, false);
  const before = rows();
  assert.equal(await localSupervisor({ ...leaf, ticket: 2 })(jobs, mcp, 1), null);
  const job = await start(mcp, { ticket: 2, writesWorkspace: false });
  const first = await Promise.race([job.closed, job.result]);
  assert.deepEqual(first, { confirmed: true, pid: job.pid, code: 0, signal: null });
  const receipt = await job.result;
  assert.deepEqual(receipt, { jobId: job.jobId, status: "succeeded", revision: 1, output: "42" });
  assert.equal(await job.ready, true);
  assert.equal(await jobs.publication(mcp, job.jobId), null);
  assert.equal(await jobs.status(ui, job.jobId), null);
  assert.equal(await jobs.cancel(ui, job.jobId), null);
  assert.equal(await jobs.status(mcp, job.jobId), receipt);
  assert.equal(await jobs.cancel(mcp, job.jobId), receipt);
  assert.equal(await jobs.cancel(mcp, job.jobId), receipt);
  assert.deepEqual(rows(), before);
});

test("cancel a read-only native worker without changing another result-only job", async t => {
  const { jobs, start, ui, mcp, rows } = await fixture(t, false);
  const before = rows();
  const blocked = await start(mcp, { writesWorkspace: false });
  assert.equal(await blocked.progress, true);
  const peer = await start(ui, { ticket: 2, writesWorkspace: false });
  const stoppedWorker = stopped(t, blocked, { status: "cancelled" });
  const first = jobs.cancel(mcp, blocked.jobId);
  const duplicate = jobs.cancel(mcp, blocked.jobId);
  const cancelled = await stoppedWorker;
  assert.equal(await first, cancelled);
  assert.equal(await duplicate, cancelled);
  assert.equal(await jobs.cancel(mcp, blocked.jobId), cancelled);
  assert.equal(await jobs.publication(mcp, blocked.jobId), null);
  assert.deepEqual(await peer.result, { jobId: peer.jobId, status: "succeeded", revision: 1, output: "42" });
  assert.deepEqual(rows(), before);
});

test("result-only jobs recheck the grant and snapshot after accepted native output", async t => {
  for (const [failure, reason] of [["revoke", "authorization_changed"], ["replaceHead", "stale_workspace"]]) {
    const context = await fixture(t, false);
    const { jobs, start, mcp, rows, read } = context;
    let after;
    const job = await start(mcp, { ticket: 2, writesWorkspace: false, inspect(out, err) {
      assert.equal(leaf.inspect(out, err), true);
      // This synchronous fixture runs after child exit and output, but
      // before result settlement. No sleeps or request scheduling guesses.
      context[failure]();
      after = rows();
      return true;
    } });
    assert.equal((await job.closed).confirmed, true);
    const receipt = await job.result;
    assert.deepEqual(receipt, { jobId: job.jobId, status: "failed", reason });
    assert.equal(await job.ready, false);
    assert.deepEqual(rows(), after);
    assert.equal((await read()).revision, 1);
    assert.deepEqual((await read()).artifacts, { "kept.wasm": "AGFzbQEAAAA=" });
    assert.equal(await jobs.publication(mcp, job.jobId), null);
    assert.equal(await jobs.status(mcp, job.jobId), failure === "revoke" ? null : receipt);
    assert.equal(await jobs.cancel(mcp, job.jobId), failure === "revoke" ? null : receipt);
  }
});

test("shutdown joins concurrent cancellation and drains only its own jobs", { timeout: 8000 }, async t => {
  const { jobs, start, ui, mcp, rows } = await fixture(t, false);
  const before = rows();
  let ticket = 2;
  const adapter = supervisedAdapter({
    select(path, data) { return path === "/api/mcp" ? data : null; },
    start: (...args) => localSupervisor({ ...leaf, ticket, writesWorkspace: false })(...args),
  });
  const done = await adapter.start(jobs, mcp, 1);
  const success = await done.result;
  assert.equal(success.output, "42");
  ticket = 1;

  // Separate OS reaping from the registry's final acknowledgement. Release
  // the barrier explicitly so shutdown cannot pass on a pipe closure alone.
  const reaped = Promise.withResolvers(), release = Promise.withResolvers();
  let stops = 0;
  const delayed = {
    start: (request, options) => jobs.start(request, { ...options, async stopAndReap(id) {
      stops++;
      const confirmed = await options.stopAndReap(id);
      reaped.resolve(confirmed);
      await release.promise;
      return confirmed;
    } }),
  };
  const one = await adapter.start(delayed, mcp, 1);
  const two = await adapter.start(jobs, ui, 1);
  const peer = await start(ui, { writesWorkspace: false });
  for (const job of [one, two, peer]) assert.equal(await job.progress, true);
  assert.equal(await jobs.cancel(ui, one.jobId), null);
  const cancel = jobs.cancel(mcp, one.jobId);
  const drain = adapter.shutdown();
  try {
    assert.equal(adapter.shutdown(), drain);
    assert.ok(one.signal.aborted && two.signal.aborted);
    assert.equal(await adapter.start(jobs, ui, 1), null);
    assert.equal(await reaped.promise, true);
    assert.equal(await Promise.race([drain, Promise.resolve("pending")]), "pending");
    assert.equal((await jobs.status(mcp, one.jobId)).status, "cancelling");
  } finally { release.resolve(); }
  assert.equal(await drain, true);
  assert.equal(stops, 1);
  assert.equal(await cancel, await stopped(t, one, { status: "cancelled" }));
  assert.equal(await jobs.cancel(ui, two.jobId), await stopped(t, two, { status: "cancelled" }));
  assert.equal((await jobs.status(ui, peer.jobId)).status, "pending");
  assert.equal(peer.signal.aborted, false);
  await jobs.cancel(ui, peer.jobId);
  await stopped(t, peer, { status: "cancelled" });
  assert.equal(await adapter.start(jobs, ui, 1), null);
  assert.equal(adapter.select("/api/mcp", "status"), "status");
  assert.equal(await jobs.status(mcp, done.jobId), success);
  assert.equal(await jobs.cancel(mcp, done.jobId), success);
  assert.deepEqual(rows(), before);
});

test("shutdown fences admission before spawn and after verified exit before commit", async t => {
  const { jobs, ui, rows, publish } = await fixture(t);
  const before = rows();
  const adapter = supervisedAdapter({ start: localSupervisor({ ...leaf, ticket: 2 }) });
  const ready = await adapter.start(jobs, ui, 1);
  assert.equal(await ready.ready, true);
  const gate = await jobs.publication(ui, ready.jobId);
  const entered = Promise.withResolvers(), release = Promise.withResolvers();
  const pending = adapter.start({
    async start(request, options) {
      const job = await jobs.start(request, options);
      entered.resolve();
      await release.promise;
      return job;
    },
  }, ui, 1);
  await entered.promise;
  const drain = adapter.shutdown();
  assert.equal(ready.signal.aborted, true);
  try {
    await assert.rejects(publish(gate), { name: "AbortError" });
    assert.equal(await Promise.race([drain, Promise.resolve("pending")]), "pending");
  } finally { release.resolve(); }
  const late = await pending;
  assert.equal(late.pid, null);
  assert.equal(await drain, true);
  await stopped(t, late, { status: "cancelled" });
  assert.deepEqual(await ready.result, { jobId: ready.jobId, status: "cancelled" });
  assert.deepEqual(rows(), before);
});

test("shutdown never reports an unconfirmed teardown as clean", async t => {
  const { jobs, ui } = await fixture(t);
  const adapter = supervisedAdapter({ start: localSupervisor(leaf) });
  const job = await adapter.start({
    start: (request, options) => jobs.start(request, { ...options, async stopAndReap(id) {
      await options.stopAndReap(id);
      return false;
    } }),
  }, ui, 1);
  assert.equal(await job.progress, true);
  await jobs.cancel(ui, job.jobId);
  await stopped(t, job, { status: "failed", reason: "teardown_unconfirmed" });
  assert.equal(await adapter.shutdown(), false);
  assert.equal(await adapter.shutdown(), false);
});
