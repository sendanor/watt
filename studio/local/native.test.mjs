import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, rmdirSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { initOwner, localAuth } from "./auth.mjs";
import { d1, openDatabase } from "./database.mjs";
import { localJobs } from "./jobs.mjs";
import { createNativeRunner } from "./native.mjs";
import { issue } from "../site/worker/access.mjs";

// Binary encoding of examples/hello.wat, without name or producer sections.
const hello = Buffer.from("0061736d010000000105016000017f03020100070801046d61696e00000a06010400412a0b", "hex");
const executable = process.env.WATT_NATIVE_TEST_EXECUTABLE;
const sha256 = process.env.WATT_NATIVE_TEST_SHA256;
const origin = "http://127.0.0.1:8787";

test("operator-pinned C0 leaf returns only a verified native result", {
  skip: !executable && !sha256 && "Set WATT_NATIVE_TEST_EXECUTABLE and WATT_NATIVE_TEST_SHA256",
  timeout: 10000,
}, async t => {
  const scratch = mkdtempSync(join(tmpdir(), "watt-native-"));
  const database = openDatabase(":memory:", fileURLToPath(new URL("../site/drizzle/", import.meta.url)));
  const DB = d1(database);
  initOwner(database);
  const auth = localAuth(database);
  const owner = database.prepare("SELECT id FROM watt_local_owner").get().id;
  const jobs = localJobs({ origin, auth, database, env: { DB } });
  const key = await issue(DB, owner, origin + "/api/mcp", "native receipt", false);
  const request = new Request(origin + "/api/mcp", {
    method: "POST", headers: { Host: new URL(origin).host, Authorization: "Bearer " + key.token },
    body: JSON.stringify({ executable: "ignored", args: ["--wasi"], env: { HOME: "ignored" } }),
  });
  const rows = () => ["disks", "disk_parts"].map(table => database.prepare("SELECT * FROM " + table).all());
  const before = rows();
  const live = [];
  t.after(async () => {
    try { await Promise.all(live.map(job => jobs.cancel(request, job.jobId))); }
    finally { database.close(); rmdirSync(scratch); }
  });
  const config = { executable, sha256, scratch, inputBytes: 64, outputBytes: 4096, timeoutMs: 2000 };
  const run = createNativeRunner(config);
  async function launch(pending) {
    const job = await pending;
    assert.ok(job);
    live.push(job);
    return job;
  }
  async function terminal(job, receipt) {
    const observed = { jobId: job.jobId, ...receipt };
    assert.deepEqual(await job.result, observed);
    const child = await Promise.race([job.closed, Promise.resolve(false)]);
    assert.equal(child.confirmed, true);
    assert.equal(child.pid, job.pid);
    if (job.pid) assert.throws(() => process.kill(job.pid, 0), { code: "ESRCH" });
    t.diagnostic(JSON.stringify({ ...child, ...receipt }));
    assert.equal(await job.ready, receipt.status === "succeeded");
    assert.equal(await jobs.publication(request, job.jobId), null);
    assert.deepEqual(await jobs.cancel(request, job.jobId), observed);
    assert.deepEqual(await jobs.status(request, job.jobId), observed);
  }
  const success = { status: "succeeded", revision: 0, output: "42\n" };

  await t.test("bad pin, stale head, excess bytes, malformed module, memory and imports", async () => {
    assert.throws(() => createNativeRunner({ ...config, sha256: "0".repeat(64) }), /changed/);
    assert.equal(await run(jobs, request, 1, hello), null);
    await assert.rejects(run(jobs, request, 0, Buffer.alloc(65)), /input/);
    await assert.rejects(run(jobs, request, 0, new Uint8Array(new SharedArrayBuffer(37))), /input/);
    await assert.rejects(run(jobs, request, 0, hello.subarray(0, -1)), /module/);
    const other = Buffer.from(hello);
    other.write("else", other.indexOf("main"));
    await assert.rejects(run(jobs, request, 0, other), /main/);
    for (const [at, section] of [[19, "0503010001"], [15, "020701016101620000"]]) {
      const input = Buffer.concat([hello.subarray(0, at), Buffer.from(section, "hex"), hello.subarray(at)]);
      assert.ok(WebAssembly.validate(input));
      await assert.rejects(run(jobs, request, 0, input), /section/);
    }
    assert.deepEqual(readdirSync(scratch), []);
  });

  await t.test("private immutable copy, cancellation isolated to one worker and terminal receipts", async () => {
    const bytes = Buffer.from(hello);
    const first = launch(run(jobs, request, 0, bytes));
    bytes.fill(0);
    const kept = await first;
    const stopped = await launch(run(jobs, request, 0, hello));
    assert.ok(kept.pid && stopped.pid && kept.pid !== stopped.pid);
    const dirs = readdirSync(scratch);
    assert.equal(dirs.length, 2);
    for (const dir of dirs) {
      assert.equal(statSync(join(scratch, dir)).mode & 0o077, 0);
      assert.equal(statSync(join(scratch, dir, "input.wasm")).mode & 0o277, 0);
    }
    await jobs.cancel(request, stopped.jobId);
    await terminal(stopped, { status: "cancelled" });
    await terminal(kept, success);
    assert.deepEqual(readdirSync(scratch), []);
  });

  await t.test("native trap, output limit and deadlines retire privately before recovery", async () => {
    const short = createNativeRunner({ ...config, outputBytes: 2 });
    const slow = createNativeRunner({ ...config, timeoutMs: 50 });
    const trap = Buffer.concat([hello.subarray(0, -8), Buffer.from("0a05010300000b", "hex")]);
    await terminal(await launch(run(jobs, request, 0, trap)), { status: "failed", reason: "native_failed" });
    await terminal(await launch(short(jobs, request, 0, hello)), { status: "failed", reason: "output_limit" });
    const busy = { async start(...args) { await delay(80); return jobs.start(...args); } };
    const expired = await launch(slow(busy, request, 0, hello));
    await terminal(expired, { status: "failed", reason: "deadline_exceeded" });
    assert.equal(expired.pid, null);
    // Hold the host callback past its deadline even when C0 finishes quickly.
    // A late pipe delivery or close must never become a successful receipt.
    const late = await launch(slow(jobs, request, 0, hello));
    assert.ok(late.pid);
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 80);
    await terminal(late, { status: "failed", reason: "deadline_exceeded" });
    assert.deepEqual(readdirSync(scratch), []);
    await terminal(await launch(run(jobs, request, 0, hello)), success);
  });
  assert.deepEqual(rows(), before);
  assert.deepEqual(readdirSync(scratch), []);
});
