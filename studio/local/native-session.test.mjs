import assert from "node:assert/strict";
import { ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { setImmediate } from "node:timers/promises";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { allowed, digest } from "../site/worker/access.mjs";
import { commit } from "../site/worker/disk.mjs";
import { initialize, listener, loadStage, openState } from "./server.mjs";
import { readPrivateFile } from "./ui/paths.mjs";

const { WATT_NATIVE_TEST_STAGE: stage, WATT_NATIVE_TEST_STAGE_SHA256: stagePin,
  WATT_NATIVE_TEST_EXECUTABLE: executable, WATT_NATIVE_TEST_SHA256: sha256 } = process.env;

test("session MCP checks the live head after native exit and shares the UI compute quota", {
  skip: ![stage, stagePin, executable, sha256].some(Boolean) && "Set the four native test pins",
  timeout: 20_000,
}, async t => {
  assert.ok(stage && stagePin && executable && sha256);
  const manifest = readPrivateFile(join(stage, "local-stage.json"));
  assert.equal(createHash("sha256").update(manifest).digest("hex"), stagePin);
  const sealed = loadStage(stage);
  assert.equal(sealed.wattSha256, sha256);

  const root = mkdtempSync(join(tmpdir(), "watt-native-session-"));
  const statePath = join(root, "state"), scratch = join(root, "run");
  let state, server;
  t.after(async () => {
    try {
      if (server?.listening) {
        server.closeAllConnections();
        await new Promise(resolve => server.close(resolve));
      }
      if (server) assert.equal(await server.shutdownJobs(), true);
    } finally {
      state?.database.close();
      rmSync(root, { force: true, recursive: true });
    }
  });
  mkdirSync(scratch, { mode: 0o700 });
  const token = initialize(statePath);
  state = openState(statePath);
  const { database, env: { DB } } = state;
  const owner = database.prepare("SELECT id FROM watt_local_owner").get().id;
  const path = "signed.watt";
  const disk = (revision, value) => ({ revision, directories: [], artifacts: {},
    files: { [path]: '(module (func (export "main") (result i32) i32.const ' + value + '))' } });
  const snapshot = (diskOwner = owner) => ({
    head: database.prepare("SELECT revision,files FROM disks WHERE owner=?").get(diskOwner),
    rows: database.prepare("SELECT path,body FROM disk_parts WHERE owner=? ORDER BY path").all(diskOwner),
  });
  assert.deepEqual(await commit(DB, owner, disk(0, -123)), { revision: 1 });
  const initial = snapshot();
  const fuel = 1_000;
  const executionProfile = { engine: "Wasmtime", version: "48.0.12", fuel, unit: "Wasmtime fuel" };
  server = listener({ ...state, ...sealed, nativeConfig: {
    enabled: true, executable, sha256, scratch, inputBytes: 65536, outputBytes: 4096,
    timeoutMs: 2000, fuel, active: 1, retained: 2,
  } });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
  const post = (route, body, headers = {}, signal = t.signal) => fetch(origin + route, {
    method: "POST", redirect: "error", signal,
    headers: { Origin: origin, "Content-Type": "application/json", Connection: "close", ...headers },
    body: JSON.stringify(body),
  });
  const login = await post("/api/local/sign-in", { token });
  assert.equal(login.status, 200);
  await login.json();
  const auth = { Cookie: login.headers.get("set-cookie").split(";")[0],
    "X-Watt-Studio": "1", "X-Watt-Profile": await digest("profile:" + owner) };
  const rpc = (args, headers = auth, signal) => post("/mcp", {
    jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "run", arguments: args },
  }, headers, signal);
  const identity = await digest("limits:" + owner);
  const buckets = ["minute", "day"].flatMap(period =>
    ["user:" + identity, "site"].map(scope => "compute:" + period + ":" + scope));
  const quota = database.prepare("SELECT until,used FROM limits WHERE bucket=?");
  const counts = () => buckets.map(bucket => quota.get(bucket));

  // Observe the actual executable and stream closure. Never synthesize a reply.
  const events = [];
  let atSpawn, pause;
  const spawn = ChildProcess.prototype.spawn;
  t.mock.method(ChildProcess.prototype, "spawn", function(options) {
    const rc = spawn.call(this, options);
    if (options.file === executable) {
      if (pause) {
        const ready = pause;
        pause = undefined;
        assert.ok(this.kill("SIGSTOP"));
        ready(this);
      }
      const action = atSpawn;
      atSpawn = undefined;
      this.once("spawn", () => { events.push("spawn"); action?.(); });
      this.once("exit", (code, signal) => events.push(["exit", code, signal]));
      this.once("close", () => events.push("close"));
    }
    return rc;
  });
  const before = counts();
  const missing = await rpc({ path }, {});
  assert.equal(missing.status, 401);
  await missing.json();
  assert.equal((await (await rpc({ path, revision: 1 })).json()).error.code, -32602);
  assert.deepEqual(counts(), before);
  assert.deepEqual(events, []);

  async function check(revision, expected, steps) {
    const prior = counts();
    const response = await rpc({ path });
    assert.equal(response.status, 200);
    const { result } = await response.json();
    assert.equal(result.isError, !expected.passed);
    assert.deepEqual(result.structuredContent, { revision, path, executionProfile, ...expected });
    assert.deepEqual(JSON.parse(result.content[0].text), result.structuredContent);
    for (const [i, row] of counts().entries()) {
      assert.equal(row.used, row.until === prior[i]?.until ? prior[i].used + 1 : 1);
    }
    assert.deepEqual(events.splice(0), steps);
    assert.deepEqual(readdirSync(scratch), []);
  }
  // Start a real UI disconnect, then execute its SQLite deletion on the
  // native process's spawn event, before observing exit or releasing output.
  const link = await post("/api/studio",
    { action: "connect", label: "In-flight read", writable: false }, auth);
  assert.equal(link.status, 200);
  const grant = await link.json();
  const external = () => post("/api/mcp", {
    jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "run", arguments: { path } },
  }, { Authorization: "Bearer " + grant.token });
  const held = Promise.withResolvers();
  const original = DB.prepare;
  const barrier = t.mock.method(DB, "prepare", function(sql) {
    const statement = original.call(this, sql);
    if (sql !== "DELETE FROM grants WHERE owner=? AND id=?") return statement;
    return {
      bind(...args) {
        const bound = statement.bind(...args);
        return { run() {
          const done = Promise.withResolvers();
          held.resolve(() => {
            done.resolve(bound.run());
            assert.equal(database.prepare("SELECT count(*) AS n FROM grants WHERE id=?").get(grant.id).n, 0);
            events.push("revoked");
          });
          return done.promise;
        } };
      },
    };
  });
  const disconnect = post("/api/studio", { action: "disconnect", id: grant.id }, auth);
  const prior = counts();
  let rejected;
  const release = await Promise.race([held.promise, disconnect.then(() => assert.fail("Missing grant deletion"))]);
  let released = false;
  atSpawn = () => { released = true; release(); };
  try {
    rejected = await external();
  } finally {
    // A launch failure must not leave the UI waiting on the test barrier.
    atSpawn = undefined;
    barrier.mock.restore();
    if (!released) release();
  }
  const ended = await disconnect;
  assert.equal(ended.status, 200);
  assert.equal((await ended.json()).connected, false);
  assert.equal(rejected.status, 200);
  const { result } = await rejected.json();
  assert.equal(result.isError, true);
  assert.deepEqual(result.structuredContent, {
    revision: 1, path, executionProfile, passed: false,
    errorCode: "host_error", output: "Error: Native execution failed",
  });
  assert.deepEqual(JSON.parse(result.content[0].text), result.structuredContent);
  assert.deepEqual(events.splice(0), ["spawn", "revoked", ["exit", 0, null], "close"]);
  for (const [i, row] of counts().entries()) {
    assert.equal(row.used, row.until === prior[i]?.until ? prior[i].used + 1 : 1);
  }
  const after = counts();
  const deniedBearer = await external();
  assert.equal(deniedBearer.status, 401);
  await deniedBearer.arrayBuffer();
  assert.deepEqual(counts(), after);
  assert.deepEqual(events, []);
  assert.deepEqual(readdirSync(scratch), []);
  assert.deepEqual(snapshot(), initial);
  // The independent signed-in session can immediately submit another job.

  const ordinary = ["spawn", ["exit", 0, null], "close"];
  await check(1, { passed: true, output: "-123" }, ordinary);
  assert.deepEqual(snapshot(), initial);

  // Pause only our own real C0 leaf, before it can return a fast answer.
  // An observed Linux task stop is the barrier. A timer or a pending fetch
  // alone would not demonstrate interruption of an already launched job.
  if (process.platform === "linux") {
    const stopped = ["spawn", ["exit", null, "SIGKILL"], "close"];
    const waitForStop = async child => {
      for (;;) {
        t.signal.throwIfAborted();
        const status = readFileSync("/proc/" + child.pid + "/status", "utf8");
        if (/^State:\s+T\s/m.test(status)) return;
        await setImmediate();
      }
    };
    for (const disconnect of [false, true]) {
      const prior = counts();
      const controller = new AbortController();
      const launched = Promise.withResolvers();
      pause = launched.resolve;
      const response = rpc({ path }, auth, AbortSignal.any([t.signal, controller.signal]));
      const child = await Promise.race([launched.promise,
        response.then(() => assert.fail("Expected an admitted child"))]);
      const closed = once(child, "close", { signal: t.signal });
      try {
        await waitForStop(child);
        assert.equal(child.exitCode, null);
        assert.equal(child.signalCode, null);
        assert.deepEqual(snapshot(), initial);
        if (disconnect) {
          // The client can observe only its own AbortError. Observe the real
          // reply before the listener discards it on a closed connection.
          // An unrelated timeout also kills the leaf but must fail this test.
          const replies = [];
          const json = Response.json;
          const observer = t.mock.method(Response, "json", function(body, init) {
            const reply = json.call(this, body, init);
            if (body?.id === 1 && body?.jsonrpc === "2.0")
              replies.push({ events: [...events], result: body.result });
            return reply;
          });
          try {
            controller.abort();
            await assert.rejects(response, { name: "AbortError" });
            await closed;
            await setImmediate();
          } finally { observer.mock.restore(); }
          assert.equal(replies.length, 1);
          assert.deepEqual(replies[0].events, stopped);
          const { result } = replies[0];
          assert.equal(result.isError, true);
          assert.deepEqual(result.structuredContent, {
            revision: 1, path, executionProfile, passed: false,
            errorCode: "cancelled", output: "Error: Execution cancelled",
          });
        } else {
          const reply = await response;
          assert.equal(reply.status, 200);
          const { result } = await reply.json();
          assert.equal(result.isError, true);
          assert.deepEqual(result.structuredContent, {
            revision: 1, path, executionProfile, passed: false,
            errorCode: "timeout", output: "Error: Execution deadline exceeded",
          });
          assert.deepEqual(events, stopped);
        }
        assert.deepEqual(await closed, [null, "SIGKILL"]);
        await setImmediate();
        assert.deepEqual(events.splice(0), stopped);
        assert.throws(() => readFileSync("/proc/" + child.pid + "/status"), { code: "ENOENT" });
      } finally {
        if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
      }
      assert.deepEqual(readdirSync(scratch), []);
      assert.deepEqual(snapshot(), initial);
      for (const [i, row] of counts().entries()) {
        assert.equal(row.used, row.until === prior[i]?.until ? prior[i].used + 1 : 1);
      }
      await check(1, { passed: true, output: "-123" }, ordinary);
    }
  }

  // Prepare an independent write. Release its real synchronous SQLite batch
  // on the child's spawn event, before the service can observe its exit.
  const ready = Promise.withResolvers();
  let changed;
  const edit = commit({ ...DB, batch(statements) {
    const done = Promise.withResolvers();
    ready.resolve(() => {
      assert.deepEqual(snapshot(), initial);
      done.resolve(DB.batch(statements));
      changed = snapshot();
      assert.equal(changed.head.revision, 2);
      events.push("commit");
    });
    return done.promise;
  } }, owner, disk(1, -124));
  atSpawn = await Promise.race([ready.promise, edit.then(() => assert.fail("Missing SQL batch"))]);
  await check(1, { passed: false, errorCode: "host_error", output: "Error: Native execution failed" },
    ["spawn", "commit", ["exit", 0, null], "close"]);
  assert.deepEqual(await edit, { revision: 2 });
  assert.deepEqual(snapshot(), changed);
  assert.equal(changed.rows.length, 1);
  assert.equal(changed.rows[0].body, disk(1, -124).files[path]);
  await check(2, { passed: true, output: "-124" }, ordinary);

  // Prepare a separately created disk at the same revision. Move it into
  // place on the registry's session lookup, after staging the old module
  // and before the snapshot check in localJobs.start.
  const replacementOwner = "same-revision-fixture";
  assert.deepEqual(await commit(DB, replacementOwner, disk(0, -125)), { revision: 1 });
  assert.deepEqual(await commit(DB, replacementOwner, disk(1, -126)), { revision: 2 });
  const replacement = snapshot(replacementOwner);
  assert.equal(replacement.head.revision, changed.head.revision);
  assert.notEqual(JSON.parse(replacement.head.files).stamp, JSON.parse(changed.head.files).stamp);
  const recreate = [
    DB.prepare("DELETE FROM disk_parts WHERE owner=?").bind(owner),
    DB.prepare("DELETE FROM disks WHERE owner=?").bind(owner),
    DB.prepare("UPDATE disks SET owner=? WHERE owner=?").bind(owner, replacementOwner),
    DB.prepare("UPDATE disk_parts SET owner=? WHERE owner=?").bind(owner, replacementOwner),
  ];
  let swapped;
  const session = state.auth.session;
  const admission = t.mock.method(state.auth, "session", function(headers, audience) {
    const current = session.call(this, headers, audience);
    const staged = readdirSync(scratch);
    if (!swapped && staged.length) {
      assert.equal(current?.owner, owner);
      assert.equal(staged.length, 1);
      assert.deepEqual(readdirSync(join(scratch, staged[0])), ["input.wasm"]);
      assert.deepEqual(snapshot(), changed);
      // The local D1 adapter runs the real SQLite transaction synchronously.
      swapped = DB.batch(recreate);
      assert.deepEqual(snapshot(), replacement);
      events.push("recreated");
    }
    return current;
  });
  try {
    await check(2, { passed: false, errorCode: "host_error", output: "Error: Native execution failed" },
      ["recreated"]);
  } finally { admission.mock.restore(); }
  assert.deepEqual((await swapped).map(row => row.meta.changes), [1, 1, 1, 1]);
  assert.deepEqual(snapshot(replacementOwner), { head: undefined, rows: [] });
  assert.deepEqual(snapshot(), replacement);
  await check(2, { passed: true, output: "-126" }, ordinary);

  // Hold just the quota clock inside this window while reserving real slots.
  // Leave the actual process supervisor and its monotonic deadlines untouched.
  const now = Date.now();
  t.mock.method(Date, "now", () => now);
  let reserved = 0;
  while (await allowed(DB, owner, "compute")) assert.ok(++reserved <= 20);
  const full = counts();
  assert.equal(full[0].used, 20);
  assert.equal((await (await rpc({ path })).json()).error.code, -32029);
  assert.deepEqual(counts(), full);
  const denied = await post("/api/studio", { action: "shell", raw: "run " + path, revision: 2 }, auth);
  assert.equal(denied.status, 400);
  assert.equal((await denied.json()).error, "Compute limit reached.");
  assert.deepEqual(counts(), full);
  assert.deepEqual(events, []);
  assert.deepEqual(snapshot(), replacement);
  assert.deepEqual(readdirSync(scratch), []);
});
