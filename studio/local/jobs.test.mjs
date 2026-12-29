import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { localJobs } from "./jobs.mjs";
import { d1, openDatabase } from "./database.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { digest, issue } from "../site/worker/access.mjs";
import { commit, snapshot } from "../site/worker/disk.mjs";

const origin = "http://127.0.0.1:8787";
const host = new URL(origin).host;
const options = { revision: 1, stopAndReap: () => true, canPublish: () => true };

// Exercise the real credentials and workspace heads without starting a worker.
async function fixture(t) {
  const database = openDatabase(":memory:", fileURLToPath(new URL("../site/drizzle/", import.meta.url)));
  t.after(() => database.close());
  const DB = d1(database);
  const token = initOwner(database);
  const auth = localAuth(database);
  const owner = database.prepare("SELECT id FROM watt_local_owner").get().id;
  const profile = await digest("profile:" + owner);
  const browser = signal => new Request(origin + "/api/studio", {
    method: "POST", signal, headers: { Host: host, Origin: origin,
      Cookie: auth.login(token, origin).cookie.split(";")[0],
      "X-Watt-Studio": "1", "X-Watt-Profile": profile },
  });
  async function bearer(user = owner) {
    const grant = await issue(DB, user, origin + "/api/mcp", "Job limit fixture", false);
    return new Request(origin + "/api/mcp", {
      method: "POST", headers: { Host: host, Authorization: "Bearer " + grant.token },
    });
  }
  async function save(user = owner) {
    await commit(DB, user, await snapshot(DB, user));
    return database.prepare("SELECT json_extract(files,'$.stamp') AS stamp FROM disks WHERE owner=?").get(user).stamp;
  }
  const registry = limits => localJobs({ origin, auth, database, env: { DB } }, limits);
  return { database, owner, auth, browser, bearer, save, registry };
}

test("operator limits are explicit and a bounded registry requires the selected layout 2 head", async t => {
  const { database, owner, registry, browser, save } = await fixture(t);
  for (const n of [undefined, 0, -1, 1.5, "1", Number.MAX_SAFE_INTEGER + 1]) {
    assert.throws(() => registry({ active: n, retained: 1 }), /Invalid native job limits/);
    assert.throws(() => registry({ active: 1, retained: n }), /Invalid native job limits/);
  }
  assert.throws(() => registry(null), /Invalid native job limits/);
  assert.throws(() => registry(Object.create({ active: 1, retained: 1 })), /Invalid native job limits/);
  const ui = browser();
  const initial = { ...options, revision: 0 };
  const fixtureJobs = registry();
  const old = await fixtureJobs.start(ui, initial);
  assert.equal((await old.completeResult("0")).status, "succeeded");
  assert.equal(await fixtureJobs.start(ui, initial, undefined), null);
  const jobs = registry({ active: 1, retained: 1 });
  assert.equal(await jobs.start(ui, initial, "initial"), null);
  database.prepare("INSERT INTO disks(owner,revision,files) VALUES(?,1,'{}')").run(owner);
  assert.equal(await jobs.start(ui, options, "legacy"), null);
  database.prepare("DELETE FROM disks WHERE owner=?").run(owner);
  const stamp = await save();
  assert.equal(await jobs.start(ui, options), null);
  assert.equal(await jobs.start(ui, initial, stamp), null);
  for (const wrong of [undefined, null, "", { stamp }, "stamp:" + stamp])
    assert.equal(await jobs.start(ui, options, wrong), null);
  // The same owner and revision can name different bytes after recreation.
  database.prepare("DELETE FROM disk_parts WHERE owner=?").run(owner);
  database.prepare("DELETE FROM disks WHERE owner=?").run(owner);
  const fresh = await save();
  assert.notEqual(fresh, stamp);
  assert.equal(await jobs.start(ui, options, stamp), null);
  const job = await jobs.start(ui, options, fresh);
  await save();
  assert.equal((await job.completeResult("42")).reason, "stale_workspace");
});

test("admission and publication recheck a live credential and the initiating request", async t => {
  const { auth, browser, save, registry } = await fixture(t);
  const jobs = registry({ active: 1, retained: 1 });
  const stamp = await save();
  const ui = browser();
  const admission = jobs.start(ui, options, stamp);
  auth.logout(ui.headers, origin);
  assert.equal(await admission, null);
  const disconnect = new AbortController();
  const interrupted = jobs.start(browser(disconnect.signal), options, stamp);
  disconnect.abort();
  assert.equal(await interrupted, null);
  const live = browser();
  const started = await jobs.start(live, options, stamp);
  auth.logout(live.headers, origin);
  assert.equal((await started.completeResult("42")).reason, "authorization_changed");
  const late = new AbortController();
  const pending = await jobs.start(browser(late.signal), options, stamp);
  late.abort();
  assert.equal((await pending.completeResult("42")).status, "cancelled");
});

test("all actors share admission and cancellation holds a slot until confirmed teardown", async t => {
  const { registry, browser, bearer, save } = await fixture(t);
  const limits = { active: 1, retained: 1 };
  const jobs = registry(limits);
  limits.active = limits.retained = 9;
  const ui = browser(), other = "local:" + "f".repeat(64);
  const mcp = await bearer(other);
  const stamp = await save(), otherStamp = await save(other);
  assert.equal(await jobs.start(mcp, options, stamp), null);
  assert.equal(await jobs.start(mcp, { ...options, writesWorkspace: true }, otherStamp), null);
  const stopped = Promise.withResolvers();
  let stops = 0;
  const slow = { ...options, stopAndReap: () => { stops++; return stopped.promise; } };
  const [job, denied] = await Promise.all([jobs.start(ui, slow, stamp), jobs.start(ui, slow, stamp)]);
  assert.equal(denied, null);
  assert.equal(await jobs.start(mcp, options, otherStamp), null);
  const first = jobs.cancel(ui, job.jobId);
  const again = jobs.cancel(ui, job.jobId);
  assert.equal((await jobs.status(ui, job.jobId)).status, "cancelling");
  assert.equal(await jobs.start(mcp, options, otherStamp), null);
  stopped.resolve(true);
  const receipt = await first;
  assert.equal(receipt.status, "cancelled");
  assert.equal(await again, receipt);
  assert.equal(await jobs.cancel(ui, job.jobId), receipt);
  assert.equal(stops, 1);
  const next = await jobs.start(mcp, options, otherStamp);
  assert.equal(await jobs.cancel(ui, job.jobId), receipt);
  assert.equal((await next.completeResult("42")).output, "42");
  assert.equal(await jobs.cancel(ui, job.jobId), null);
});

test("eviction follows completion order and each receipt stays private to its credential", async t => {
  const { registry, browser, bearer, save, database } = await fixture(t);
  const jobs = registry({ active: 3, retained: 2 });
  const ui = browser(), mcp = await bearer(), otherGrant = await bearer();
  const stamp = await save();
  const slow = await jobs.start(ui, options, stamp);
  const middle = await jobs.start(ui, options, stamp);
  const fast = await jobs.start(mcp, options, stamp);
  const success = await fast.completeResult("42");
  const failure = await middle.fail("native_failed");
  for (const [request, id] of [[ui, fast.jobId], [otherGrant, fast.jobId], [browser(), middle.jobId]]) {
    assert.equal(await jobs.status(request, id), null);
    assert.equal(await jobs.cancel(request, id), null);
  }
  assert.equal(await jobs.cancel(mcp, fast.jobId), success);
  const last = await jobs.start(mcp, options, stamp);
  const cancelled = await last.cancel();
  assert.equal(await jobs.status(mcp, fast.jobId), null);
  assert.equal(await jobs.cancel(mcp, fast.jobId), null);
  assert.equal(await jobs.cancel(ui, middle.jobId), failure);
  assert.equal((await jobs.status(ui, slow.jobId)).status, "pending");
  await slow.completeResult("7");
  assert.equal(await jobs.cancel(ui, middle.jobId), null);
  assert.equal(await jobs.cancel(mcp, last.jobId), cancelled);
  database.prepare("DELETE FROM grants").run();
  assert.equal(await jobs.status(mcp, last.jobId), null);
  assert.equal(await jobs.cancel(mcp, last.jobId), null);
});

test("eviction cannot reclaim an unconfirmed worker's slot", async t => {
  const { registry, browser, save } = await fixture(t);
  const jobs = registry({ active: 2, retained: 1 });
  const stamp = await save(), ui = browser();
  const lost = await jobs.start(ui, { ...options, stopAndReap: () => false }, stamp);
  assert.equal((await lost.cancel()).reason, "teardown_unconfirmed");
  const finished = await jobs.start(ui, options, stamp);
  assert.equal(await jobs.start(ui, options, stamp), null);
  await finished.completeResult("42");
  assert.equal(await jobs.status(ui, lost.jobId), null);
  const replacement = await jobs.start(ui, options, stamp);
  assert.equal(await jobs.start(ui, options, stamp), null);
  await replacement.cancel();
});
