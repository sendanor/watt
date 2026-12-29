import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, linkSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, unlinkSync, writeFileSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import { request as httpRequest } from "node:http";
import { DatabaseSync } from "node:sqlite";
import { d1, migrate } from "./database.mjs";
import { initialize, openState, listener, loadStage, cleanCheckout } from "./server.mjs";
import { inventory, stageIgnored, sha } from "./ui/integrity.mjs";
import { namespaceOverflowUid, validateAncestorEntries, secureAncestors } from "./ui/paths.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { localHandler } from "./handler.mjs";
import { serve } from "../site/worker/service.mjs";
import { digest, issue } from "../site/worker/access.mjs";
import { commit, snapshot } from "../site/worker/disk.mjs";
import { nativeJob } from "./job.mjs";
import { localJobs } from "./jobs.mjs";
// Check the two staged entry points without changing the deployed host.
const origin = "http://127.0.0.1:8787";
const migrations = new URL("../site/drizzle/", import.meta.url);

test("ordered persistent D1 adapter applies original migrations once and rolls back a failed batch", async () => {
  const database = new DatabaseSync(":memory:");
  try {
    const directory = new URL(migrations).pathname;
    migrate(database, directory);
    migrate(database, directory);
    assert.deepEqual(database.prepare("SELECT idx FROM watt_local_migrations ORDER BY idx").all().map(row => row.idx), [0, 1, 2, 3, 4]);
    const DB = d1(database);
    assert.equal(await DB.prepare("SELECT * FROM disks WHERE owner=?").bind("missing").first(), null);
    await assert.rejects(DB.batch([
      DB.prepare("INSERT INTO disks VALUES(?,?,?)").bind("fixture", 1, "{}"),
      DB.prepare("INSERT INTO disks VALUES(?,?,?)").bind("fixture", 2, "{}"),
    ]));
    assert.deepEqual((await DB.prepare("SELECT * FROM disks").bind().all()).results, []);
    const other = d1(database);
    await assert.rejects(DB.batch([other.prepare("INSERT INTO disks VALUES(?,?,?)").bind("other", 1, "{}")]), /Invalid database batch statement/);
    database.prepare("UPDATE watt_local_migrations SET sha256='wrong' WHERE idx=2").run();
    assert.throws(() => migrate(database, directory), /Applied migration changed/);
  } finally { database.close(); }
});

test("persistent local owner uses the actual Studio and MCP service, never Sites or forwarded headers", async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-test-"));
  const statePath = join(root, "state");
  const publicRoot = join(root, "public");
  mkdirSync(publicRoot);
  writeFileSync(join(publicRoot, "index.html"), "<h1>Local UI fixture</h1>");
  const token = initialize(statePath);
  assert.throws(() => initialize(statePath));
  let state = openState(statePath);
  const assets = inventory(publicRoot);
  let dispatch = localHandler({ origin, ...state, modules: {}, publicRoot, assets });
  const call = (path, body, headers = {}, method = "POST") => dispatch(new Request(origin + path, {
    method,
    headers: { Host: new URL(origin).host, Origin: origin, "Content-Type": "application/json", ...headers },
    body: method === "GET" ? undefined : JSON.stringify(body),
  }));
  try {
    const forged = { "oai-authenticated-user-id": "foreign", "x-forwarded-user": "foreign",
      "X-Watt-Studio": "1", "X-Watt-Profile": await digest("profile:foreign") };
    assert.equal((await call("/api/studio", { action: "workspace" }, forged)).status, 401);
    assert.equal((await call("/mcp", { jsonrpc: "2.0", id: 1, method: "ping" }, forged)).status, 401);
    assert.equal((await call("/api/mcp", { jsonrpc: "2.0", id: 1, method: "ping" }, forged)).status, 401);
    assert.equal((await call("/api/local/sign-in", { token }, { Origin: "https://other.invalid" })).status, 403);
    assert.equal((await call("/api/local/sign-in", { token: "wrong" })).status, 401);
    const login = await call("/api/local/sign-in", { token });
    assert.equal(login.status, 200);
    const setCookie = login.headers.get("set-cookie");
    assert.match(setCookie, /HttpOnly; SameSite=Strict; Max-Age=86400/);
    const cookie = setCookie.split(";")[0];
    const session = await call("/api/local/session", undefined, { Cookie: cookie }, "GET");
    assert.equal(session.status, 200);
    const { profile } = await session.json();
    assert.match(profile, /^[0-9a-f]{64}$/);
    const headers = { ...forged, Cookie: cookie, "X-Watt-Profile": profile };
    const studio = async data => {
      const result = await call("/api/studio", data, headers);
      return { status: result.status, body: await result.json() };
    };
    const before = await studio({ action: "workspace" });
    assert.equal(before.status, 200);
    assert.equal(before.body.revision, 0);
    const source = "(module (func))";
    const saved = await studio({ action: "write_source", path: "local.watt", source, revision: 0 });
    assert.equal(saved.status, 200);
    assert.equal(saved.body.revision, 1);
    assert.equal((await studio({ action: "write_source", path: "local.watt", source: "changed", revision: 0 })).status, 400);
    // Session and saved disk persist across actual close/reopen.
    state.database.close();
    state = openState(statePath);
    dispatch = localHandler({ origin, ...state, modules: {}, publicRoot, assets });
    const after = await studio({ action: "workspace" });
    assert.equal(after.body.revision, 1);
    assert.equal(after.body.files["local.watt"], source);
    const grant = await studio({ action: "connect", label: "Fixture", writable: false });
    assert.equal(grant.status, 200);
    assert.match(grant.body.token, /^watt_[a-f0-9]{64}$/);
    const mcp = async (name, args = {}) => {
      return call("/api/mcp", { jsonrpc: "2.0", id: 2, method: "tools/call", params: { name, arguments: args } },
        { Authorization: "Bearer " + grant.body.token, ...forged });
    };
    const contents = await (await mcp("read_source", { path: "local.watt" })).json();
    assert.equal(contents.result.structuredContent.source, source);
    const denied = await (await mcp("write_source", { path: "local.watt", source: "changed", revision: 1 })).json();
    assert.equal(denied.error.code, -32003);
    assert.equal((await studio({ action: "disconnect", id: grant.body.id })).status, 200);
    assert.equal((await mcp("read_source", { path: "local.watt" })).status, 401);
    assert.equal((await call("/.well-known/oauth-authorization-server", undefined, {}, "GET")).status, 404);
    assert.equal((await call("/", undefined, {}, "GET")).status, 200);
    assert.equal((await call("/state/settings.key", undefined, {}, "GET")).status, 404);
    assert.equal((await call("/local/sign-out", {}, { Cookie: cookie })).status, 303);
    assert.equal((await call("/api/local/session", undefined, { Cookie: cookie }, "GET")).status, 401);
    // The existing Sites ingress still owns its existing identity path.
    const sites = new Request(origin + "/api/studio", { method: "POST",
      headers: { ...forged, Origin: origin, "Content-Type": "application/json" },
      body: JSON.stringify({ action: "workspace" }) });
    const siteResult = await serve(sites, state.env, {});
    assert.equal(siteResult.status, 200);
    assert.equal((await siteResult.json()).revision, 0);
    assert(!readFileSync(join(statePath, "studio.sqlite")).includes(Buffer.from(token)));
  } finally {
    state.database.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("session expiry, duplicate-cookie rejection, hashed token and login rate cap", () => {
  const database = new DatabaseSync(":memory:");
  try {
    let clock = 600_000;
    const token = initOwner(database);
    const auth = localAuth(database, () => clock);
    assert.equal(database.prepare("SELECT digest FROM watt_local_owner").get().digest.length, 64);
    assert(!database.prepare("SELECT digest FROM watt_local_owner").get().digest.includes(token));
    const { cookie } = auth.login(token, origin);
    const head = new Headers({ Cookie: cookie.split(";")[0] });
    assert(auth.session(head, origin));
    const otherOrigin = "http://127.0.0.1:8788";
    assert.equal(auth.session(head, otherOrigin), null);
    const copied = new Headers({ Cookie: head.get("Cookie").replace("8787=", "8788=") });
    assert.equal(auth.session(copied, otherOrigin), null);
    assert.equal(auth.session(new Headers({ Cookie: head.get("Cookie") + "; " + head.get("Cookie") }), origin), null);
    clock += 86_400_000;
    assert.equal(auth.session(head, origin), null);
    for (let i = 0; i < 10; i++) assert.deepEqual(auth.login("invalid", origin), {});
    assert.deepEqual(auth.login(token, origin), { limited: true });
    clock += 60_000;
    assert(auth.login(token, origin).cookie);
  } finally { database.close(); }
});

test("upgrade early local session rows without preserving host-wide unbound sessions", () => {
  const database = new DatabaseSync(":memory:");
  try {
    const token = initOwner(database);
    const owner = database.prepare("SELECT id,digest FROM watt_local_owner").get();
    database.exec("DROP TABLE watt_local_sessions; CREATE TABLE watt_local_sessions (digest text PRIMARY KEY, expires integer NOT NULL); INSERT INTO watt_local_sessions VALUES ('old', 9999999999999)");
    const auth = localAuth(database);
    assert.equal(database.prepare("SELECT count(*) AS n FROM watt_local_sessions").get().n, 0);
    assert.deepEqual(database.prepare("SELECT id,digest FROM watt_local_owner").get(), owner);
    assert(auth.login(token, origin).cookie);
    assert.equal(database.prepare("SELECT audience FROM watt_local_sessions").get().audience, origin);
  } finally { database.close(); }
});

test("real loopback HTTP listener preserves login and shared Studio API over restart, rejects Host spoofing", async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-http-"));
  const statePath = join(root, "state");
  const token = initialize(statePath);
  let state = openState(statePath);
  let server = listener({ ...state, modules: {}, publicRoot: root });
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const address = server.address();
    assert.equal(address.address, "127.0.0.1");
    const base = "http://127.0.0.1:" + address.port;
    const response = await fetch(base + "/api/local/session", { headers: { "oai-authenticated-user-id": "foreign", Connection: "close" } });
    assert.equal(response.status, 401);
    assert.equal(response.headers.get("cache-control"), "private, no-store");
    // Fetch intentionally ignores a caller's Host override; use the raw
    // loopback HTTP client to model a hostile request target.
    const forged = await new Promise((resolve, reject) => {
      const req = httpRequest({ host: "127.0.0.1", port: address.port, path: "/api/local/session",
        headers: { Host: "attacker.invalid" } }, res => { res.resume(); resolve(res.statusCode); });
      req.on("error", reject);
      req.end();
    });
    assert.equal(forged, 403);
    const login = await fetch(base + "/api/local/sign-in", {
      method: "POST", headers: { Origin: base, "Content-Type": "application/json", Connection: "close" },
      body: JSON.stringify({ token }),
    });
    assert.equal(login.status, 200);
    const cookie = login.headers.get("set-cookie").split(";")[0];
    const session = await fetch(base + "/api/local/session", { headers: { Cookie: cookie, Connection: "close" } });
    assert.equal(session.status, 200);
    const profile = (await session.json()).profile;
    const workspace = async () => fetch(base + "/api/studio", {
      method: "POST", headers: { Origin: base, Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile,
        "Content-Type": "application/json", "oai-authenticated-user-id": "foreign", Connection: "close" },
      body: JSON.stringify({ action: "workspace" }),
    });
    { const result = await workspace(); assert.equal(result.status, 200); assert.equal((await result.json()).revision, 0); }
    // Stop the actual server and SQLite connection, then reopen the same
    // local files at the same origin. No external service participates.
    await new Promise(resolve => server.close(resolve));
    state.database.close();
    state = openState(statePath);
    server = listener({ ...state, modules: {}, publicRoot: root });
    server.listen(address.port, "127.0.0.1");
    await once(server, "listening");
    { const result = await workspace(); assert.equal(result.status, 200); assert.equal((await result.json()).revision, 0); }
    const signOut = await fetch(base + "/local/sign-out", {
      method: "POST", redirect: "manual", headers: { Origin: base, Cookie: cookie, Connection: "close" },
    });
    assert.equal(signOut.status, 303);
    assert.equal((await workspace()).status, 401);
  } finally {
    await new Promise(resolve => server.close(resolve));
    state.database.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("disconnecting a Studio or MCP write before SQLite begins leaves the revision available", { timeout: 10000 }, async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-disconnect-"));
  const statePath = join(root, "state");
  const token = initialize(statePath);
  const state = openState(statePath);
  const { DB } = state.env;
  let nextBatch;
  let pending;
  const env = {
    ...state.env,
    DB: {
      ...DB,
      async batch(statements, signal) {
        const batch = nextBatch;
        if (!batch) return DB.batch(statements, signal);
        nextBatch = undefined;
        batch.waiting.resolve();
        await batch.resume.promise;
        try {
          const result = await DB.batch(statements, signal);
          batch.finished.resolve(null);
          return result;
        } catch (error) {
          batch.finished.resolve(error);
          throw error;
        }
      },
    },
  };
  const server = listener({ ...state, env, modules: {}, publicRoot: root });
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const port = server.address().port;
    const base = "http://127.0.0.1:" + port;
    const jsonHeaders = { Origin: base, "Content-Type": "application/json", Connection: "close" };
    const call = (path, body, headers = {}) => fetch(base + path, {
      method: "POST", headers: { ...jsonHeaders, ...headers }, body: JSON.stringify(body),
    });
    const login = await call("/api/local/sign-in", { token });
    assert.equal(login.status, 200);
    const cookie = login.headers.get("set-cookie").split(";")[0];
    const session = await fetch(base + "/api/local/session", { headers: { Cookie: cookie, Connection: "close" } });
    assert.equal(session.status, 200);
    const { profile } = await session.json();
    const browser = { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile };
    const issue = await call("/api/studio", { action: "connect", label: "Disconnect fixture", writable: true }, browser);
    assert.equal(issue.status, 200);
    const bearer = { Authorization: "Bearer " + (await issue.json()).token };
    const workspace = async () => {
      const response = await call("/api/studio", { action: "workspace" }, browser);
      assert.equal(response.status, 200);
      return response.json();
    };
    const write = (source, revision) => ({ path: "disconnect.wat", source, revision });
    const endpoints = [
      { path: "/api/studio", headers: browser, body: args => ({ action: "write_source", ...args }) },
      { path: "/api/mcp", headers: bearer, body: args => ({
        jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "write_source", arguments: args },
      }) },
    ];
    const initial = "(module)";
    const seed = await call("/api/studio", endpoints[0].body(write(initial, 0)), browser);
    assert.equal(seed.status, 200);
    assert.equal((await seed.json()).revision, 1);

    for (const [index, endpoint] of endpoints.entries()) {
      const before = await workspace();
      const source = `(module (func (result i32) i32.const ${index + 1}))`;
      const body = endpoint.body(write(source, before.revision));
      const bytes = Buffer.from(JSON.stringify(body));
      // Send syntactically complete JSON, but close before the declared HTTP
      // body ends. A received JSON prefix must never authorize a disk write.
      await new Promise((resolve, reject) => {
        let aborting = false;
        server.once("request", (incoming, outgoing) => {
          let received = 0;
          incoming.on("data", chunk => {
            received += chunk.length;
            if (received !== bytes.length) return;
            aborting = true;
            request.destroy();
          });
          outgoing.once("close", () => {
            if (aborting) resolve();
            else reject(Error("Connection closed before the complete JSON prefix reached the server"));
          });
        });
        const request = httpRequest({ host: "127.0.0.1", port, path: endpoint.path,
          method: "POST", headers: { ...jsonHeaders, ...endpoint.headers, "Content-Length": bytes.length + 1 } });
        request.on("error", error => { if (!aborting) reject(error); });
        request.end(bytes);
      });

      assert.deepEqual(await workspace(), before);

      // Send a complete request this time. The shared service has prepared
      // a write batch, but the real SQLite adapter has not started it.
      pending = { waiting: Promise.withResolvers(), resume: Promise.withResolvers(), finished: Promise.withResolvers() };
      nextBatch = pending;
      const closed = Promise.withResolvers();
      server.once("request", (_incoming, outgoing) => outgoing.once("close", closed.resolve));
      const request = httpRequest({ host: "127.0.0.1", port, path: endpoint.path,
        method: "POST", headers: { ...jsonHeaders, ...endpoint.headers, "Content-Length": bytes.length } });
      request.on("error", () => {});
      request.end(bytes);
      await pending.waiting.promise;
      request.destroy();
      await closed.promise;
      pending.resume.resolve();
      const cancellation = await pending.finished.promise;
      assert.equal(cancellation?.name, "AbortError");
      assert.deepEqual(await workspace(), before);

      const recovered = await call(endpoint.path, body, endpoint.headers);
      assert.equal(recovered.status, 200);
      const result = await recovered.json();
      const revision = index === 0 ? result.revision : result.result?.structuredContent?.revision;
      assert.equal(revision, before.revision + 1);
      const after = await workspace();
      assert.equal(after.revision, revision);
      assert.equal(after.files["disconnect.wat"], source);
    }
  } finally {
    pending?.resume.resolve();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    state.database.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test("normal-host nobody UID is denied; restricted namespace requires exact mapping and a canonical mapped-user private anchor", () => {
  const owner = 1000, nobody = 65534;
  const entry = (path, uid, mode, canonical = path) => ({
    path, canonical,
    info: { uid, mode, isDirectory: () => true, isSymbolicLink: () => false },
  });
  const fixtures = [
    entry("/", 0, 0o755),
    entry("/home", nobody, 0o755),
    entry("/home/operator", owner, 0o700),
    entry("/home/operator/studio", owner, 0o700),
  ];
  for (const map of [
    "0 0 4294967295", // ordinary initial namespace; nobody is a real UID
    "1000 1000 2", "1000 0 1\n0 1000 1", "1000 1001 1",
    "1001 0 1", "65534 0 1", "1000 0 0", "1000 0 1 trailing",
  ]) {
    const overflow = namespaceOverflowUid(map, String(nobody), owner);
    assert.equal(overflow, null, map);
    assert.throws(() => validateAncestorEntries(fixtures, owner, overflow), /unsafe ancestor/, map);
  }
  assert.equal(namespaceOverflowUid("1000 0 1", "1000", owner), null);
  assert.equal(namespaceOverflowUid("1000 0 1", "0", owner), null);
  assert.equal(namespaceOverflowUid("1000 0 1", "65534\n1", owner), null);
  for (const map of ["      1000          0          1\n", "1000 1000 1"]) {
    const overflow = namespaceOverflowUid(map, String(nobody), owner);
    assert.equal(overflow, nobody);
    assert.equal(validateAncestorEntries(fixtures, owner, overflow).path, "/home/operator");
    assert.throws(() => validateAncestorEntries(fixtures.slice(0, 2), owner, overflow), /private mapped-user anchor/);
    const notPrivate = [fixtures[0], fixtures[1], entry("/home/operator", owner, 0o755)];
    assert.throws(() => validateAncestorEntries(notPrivate, owner, overflow), /private mapped-user anchor/);
    const notCanonical = [fixtures[0], fixtures[1], entry("/home/operator", owner, 0o700, "/elsewhere")];
    assert.throws(() => validateAncestorEntries(notCanonical, owner, overflow), /unsafe ancestor/);
    const belowAnchor = [entry("/", owner, 0o700), ...fixtures.slice(1)];
    assert.throws(() => validateAncestorEntries(belowAnchor, owner, overflow), /unsafe ancestor/);
    const arbitrary = [fixtures[0], entry("/foreign", nobody, 0o755), fixtures[2]];
    assert.throws(() => validateAncestorEntries(arbitrary, owner, overflow), /unsafe ancestor/);
    const writableHome = [fixtures[0], entry("/home", nobody, 0o777), fixtures[2]];
    assert.throws(() => validateAncestorEntries(writableHome, owner, overflow), /unsafe ancestor/);
    const sticky = [fixtures[0], entry("/tmp", nobody, 0o1777), entry("/tmp/fixture", owner, 0o700)];
    assert.equal(validateAncestorEntries(sticky, owner, overflow).path, "/tmp/fixture");
    assert.throws(() => validateAncestorEntries(sticky, owner, null), /unsafe ancestor/);
  }
  // The actual host's /proc mapping, if restricted, is independently read
  // and applied by secureAncestors. A new private temporary directory is
  // canonical and owned by the active effective UID.
  const real = mkdtempSync(join(tmpdir(), "watt-local-namespace-"));
  try { assert.equal(secureAncestors(real), real); }
  finally { rmSync(real, { recursive: true, force: true }); }
});

test("private state rejects unsafe ancestors, symlinks, hardlinks and unsafe SQLite sidecars", () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-paths-"));
  const parent = join(root, "parent"), alias = join(root, "alias");
  mkdirSync(parent, { mode: 0o700 });
  try {
    chmodSync(parent, 0o777);
    assert.throws(() => initialize(join(parent, "unsafe")), /unsafe ancestor/);
    chmodSync(parent, 0o700);
    symlinkSync(parent, alias);
    assert.throws(() => initialize(join(alias, "unsafe")), /unsafe ancestor/);
    const state = join(parent, "state");
    initialize(state);
    const linked = join(root, "linked");
    linkSync(join(state, "settings.key"), linked);
    assert.throws(() => openState(state), /regular, unlinked/);
    unlinkSync(linked);
    linkSync(join(state, "studio.sqlite"), linked);
    assert.throws(() => openState(state), /regular, unlinked/);
    unlinkSync(linked);
    symlinkSync(join(root, "missing"), join(state, "studio.sqlite-journal"));
    assert.throws(() => openState(state), /regular, unlinked/);
    unlinkSync(join(state, "studio.sqlite-journal"));
    const reopened = openState(state);
    reopened.database.close();
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("serve source pin rejects dirty, untracked and hidden index changes", () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-source-"));
  try {
    const git = (...args) => execFileSync("git", ["-C", root, ...args], { encoding: "utf8" }).trim();
    git("init", "-q");
    writeFileSync(join(root, "source"), "verified");
    git("add", "source");
    git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture");
    assert.equal(cleanCheckout(root), git("rev-parse", "HEAD"));
    writeFileSync(join(root, "source"), "changed");
    assert.throws(() => cleanCheckout(root), /clean matching/);
    git("restore", "source");
    writeFileSync(join(root, "untracked"), "");
    assert.throws(() => cleanCheckout(root), /clean matching/);
    unlinkSync(join(root, "untracked"));
    git("update-index", "--assume-unchanged", "source");
    assert.throws(() => cleanCheckout(root), /ordinary tracked/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("local stage and complete sealed UI inventory reject changed/added/missing/link assets and stale inputs", async () => {
  const stage = mkdtempSync(join(tmpdir(), "watt-local-stage-"));
  const revision = "fixture";
  const names = ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"];
  try {
    for (const dir of ["worker", "public", "dist", "dist/assets"]) mkdirSync(join(stage, dir));
    // Minimal valid empty Wasm fixtures verify manifest plumbing only.
    const binary = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]);
    const files = Object.fromEntries(names.map(name => {
      const file = "worker/" + name + ".wasm";
      writeFileSync(join(stage, file), binary);
      return [file, sha(binary)];
    }));
    const catalog = Buffer.from("[]\n");
    writeFileSync(join(stage, "public/library.json"), catalog);
    files["public/library.json"] = sha(catalog);
    writeFileSync(join(stage, "ui.tsx"), "original source");
    const manifest = { version: 2, revision, files, inputs: inventory(stage, stageIgnored) };
    writeFileSync(join(stage, "local-stage.json"), JSON.stringify(manifest), { mode: 0o600 });
    const asset = join(stage, "dist/assets/app.js");
    const original = "console.log('fixture');";
    writeFileSync(asset, original);
    writeFileSync(join(stage, "dist/index.html"), "<script src='/assets/app.js'></script>");
    writeFileSync(join(stage, "dist/library.json"), catalog);
    const seal = new URL("./ui/seal-build.mjs", import.meta.url).pathname;
    execFileSync(process.execPath, [seal, "--check-inputs"], { cwd: stage });
    execFileSync(process.execPath, [seal, "--seal"], { cwd: stage });
    const staged = loadStage(stage, revision);
    assert.deepEqual(Object.keys(staged.assets).sort(), ["assets/app.js", "index.html", "library.json"]);
    // The local handler receives only the validated asset set. A changed
    // asset after server verification is denied rather than served.
    const handler = localHandler({ origin, auth: { session: () => null }, ...staged });
    const get = path => handler(new Request(origin + path, { headers: { Host: new URL(origin).host } }));
    assert.equal((await get("/assets/app.js")).status, 200);
    writeFileSync(asset, "modified");
    assert.equal((await get("/assets/app.js")).status, 404);
    assert.throws(() => loadStage(stage, revision), /UI receipt, inventory/);
    writeFileSync(asset, original);
    writeFileSync(join(stage, "dist/extra.js"), "extra");
    assert.equal((await get("/extra.js")).status, 404);
    assert.throws(() => loadStage(stage, revision), /UI receipt, inventory/);
    unlinkSync(join(stage, "dist/extra.js"));
    unlinkSync(asset);
    assert.throws(() => loadStage(stage, revision), /UI receipt, inventory/);
    symlinkSync(join(stage, "ui.tsx"), asset);
    assert.throws(() => loadStage(stage, revision), /Unsafe local stage file/);
    unlinkSync(asset);
    writeFileSync(asset, original);
    linkSync(asset, join(stage, "other"));
    assert.throws(() => loadStage(stage, revision), /Unsafe local stage file/);
    unlinkSync(join(stage, "other"));
    assert.doesNotThrow(() => loadStage(stage, revision));
    writeFileSync(join(stage, "ui.tsx"), "changed source");
    assert.throws(() => loadStage(stage, revision), /input inventory or digest mismatch/);
    writeFileSync(join(stage, "ui.tsx"), "original source");
    chmodSync(stage, 0o755);
    assert.throws(() => loadStage(stage, revision), /directory must be private|private mapped-user anchor/);
    chmodSync(stage, 0o700);
    assert.throws(() => loadStage(stage, "different"), /source revisions differ/);
    assert.doesNotThrow(() => loadStage(stage, revision));
  } finally { rmSync(stage, { recursive: true, force: true }); }
});

// No guest runtime is needed to exercise the real local ingress, shared service
// and persisted D1-shaped SQLite transaction. Do not mark execution/cancellation
// accepted on the strength of this fixture.
test("independent local installations isolate grants and roll back real service writes after a mid-batch failure", async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-isolation-"));
  const publicRoot = join(root, "public");
  mkdirSync(publicRoot);
  writeFileSync(join(publicRoot, "index.html"), "<h1>Local fixture</h1>");
  const assets = inventory(publicRoot);
  const states = [];
  try {
    async function installation(name) {
      const dir = join(root, name);
      const token = initialize(dir);
      const state = openState(dir);
      states.push(state);
      // Same listener origin deliberately: a foreign bearer must be rejected
      // by the independent grant database, not just by the audience check.
      const handler = localHandler({ origin, ...state, modules: {}, publicRoot, assets });
      const call = async (path, body, headers = {}, method = "POST") => {
        const response = await handler(new Request(origin + path, { method,
          headers: { Host: new URL(origin).host, Origin: origin, "Content-Type": "application/json", ...headers },
          ...(method === "GET" ? {} : { body: JSON.stringify(body) }) }));
        return { status: response.status, headers: response.headers, body: await response.json() };
      };
      const login = await call("/api/local/sign-in", { token });
      assert.equal(login.status, 200);
      const cookie = login.headers.get("set-cookie").split(";")[0];
      const session = await call("/api/local/session", undefined, { Cookie: cookie }, "GET");
      assert.equal(session.status, 200);
      const profile = session.body.profile;
      const studio = body => call("/api/studio", body, { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile });
      const grant = (await studio({ action: "connect", label: "Disposable fixture", writable: true })).body;
      assert.match(grant.token, /^watt_[a-f0-9]{64}$/);
      const mcp = (tool, args, bearer = grant.token, headers = {}) => call("/api/mcp", {
        jsonrpc: "2.0", id: 1, method: "tools/call", params: {name: tool, arguments: args},
      }, { Authorization: "Bearer " + bearer, ...headers });
      return { state, call, studio, mcp, grant, cookie, profile, token };
    }
    const a = await installation("a"), b = await installation("b");
    const sourceA = "(module (func))", sourceB = "(module (func (result i32) i32.const 5))";
    assert.notEqual(a.profile, b.profile);
    const write = (source, revision) => ({action: "write_source", path: "isolated.watt", source, revision});
    assert.equal((await a.studio(write(sourceA, 0))).status, 200);
    assert.equal((await b.studio(write(sourceB, 0))).status, 200);
    assert.equal((await b.call("/api/local/sign-in", {token: a.token})).status, 401);
    assert.equal((await b.call("/api/local/session", undefined, {Cookie: a.cookie}, "GET")).status, 401);
    for (const [target, outsider] of [[a,b], [b,a]]) {
      const foreign = { "oai-authenticated-user-id": outsider.profile, "x-forwarded-user": outsider.profile };
      assert.equal((await target.mcp("read_source", {path: "isolated.watt"}, outsider.grant.token, foreign)).status, 401);
      assert.equal((await target.call("/api/studio", {action:"workspace"}, {
        ...foreign, Cookie: outsider.cookie, "X-Watt-Studio":"1", "X-Watt-Profile": outsider.profile,
      })).status, 401);
    }
    assert.equal((await a.mcp("read_source", {path: "isolated.watt"})).body.result.structuredContent.source, sourceA);
    assert.equal((await b.mcp("read_source", {path: "isolated.watt"})).body.result.structuredContent.source, sourceB);
    const db = a.state.database;
    const rows = () => ({ head: db.prepare("SELECT owner,revision,files FROM disks ORDER BY owner").all(),
      parts: db.prepare("SELECT owner,path,body FROM disk_parts ORDER BY owner,path").all() });
    const before = rows();
    // Shared service updates the disk head, then parts in one D1 batch. Make
    // the parts insert fail, after that head update, for both front doors.
    db.exec("CREATE TRIGGER reject_fixture_part BEFORE INSERT ON disk_parts WHEN NEW.path = 's/isolated.watt' BEGIN SELECT RAISE(ABORT,'fixture batch failure'); END");
    const failedUI = await a.studio(write(sourceB, 1));
    assert.equal(failedUI.status, 400);
    assert.deepEqual(rows(), before);
    const failedMCP = await a.mcp("write_source", {path:"isolated.watt", source:sourceB, revision:1});
    assert.equal(failedMCP.body.result.isError, true);
    assert.deepEqual(rows(), before);
    db.exec("DROP TRIGGER reject_fixture_part");
    const recovery = await a.mcp("write_source", {path:"isolated.watt", source:sourceB, revision:1});
    assert.equal(recovery.body.result.isError, false);
    assert.equal((await a.studio({action:"workspace"})).body.revision, 2);
    assert.equal((await b.studio({action:"workspace"})).body.revision, 1);
    assert.equal((await a.studio({action:"disconnect", id:a.grant.id})).status, 200);
    assert.equal((await a.mcp("read_source", {path:"isolated.watt"})).status, 401);
    assert.equal((await b.mcp("read_source", {path:"isolated.watt"})).body.result.structuredContent.source, sourceB);
    // Force the existing general day bucket to its documented cap. The
    // two entry points must deny the same owner's request, while the other
    // installation remains operational. No expensive guest invocation.
    const owner = db.prepare("SELECT id FROM watt_local_owner").get().id;
    const bucket = "general:day:user:" + await digest("limits:" + owner);
    const day = 86400000;
    db.prepare("UPDATE limits SET until=?, used=3000 WHERE bucket=?")
      .run((Math.floor(Date.now()/day)+1)*day, bucket);
    assert.equal((await a.studio({action:"workspace"})).status, 429);
    const secondGrant = (await b.studio({action:"connect", label:"Second fixture", writable:false})).body.token;
    const bOwner = b.state.database.prepare("SELECT id FROM watt_local_owner").get().id;
    const bBucket = "general:day:user:" + await digest("limits:" + bOwner);
    b.state.database.prepare("UPDATE limits SET until=?, used=3000 WHERE bucket=?")
      .run((Math.floor(Date.now()/day)+1)*day, bBucket);
    assert.equal((await b.mcp("read_source", {path:"isolated.watt"}, secondGrant)).body.error.code, -32029);
    assert.equal((await b.studio({action:"workspace"})).status, 429);
  } finally {
    for (const state of states) state.database.close();
    rmSync(root, {recursive:true, force:true});
  }
});


// The barriers surround the real shared workspace batch. These fixtures
// exercise persistence and cancellation receipts, not process teardown.
test("native job cancellation has one terminal result at the SQLite publication boundary", { timeout: 10000 }, async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-native-job-"));
  const statePath = join(root, "state");
  const token = initialize(statePath);
  const state = openState(statePath);
  const server = listener({ ...state, modules: {}, publicRoot: root });
  const gates = [];
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const base = "http://127.0.0.1:" + server.address().port;
    const jsonHeaders = { Origin: base, "Content-Type": "application/json", Connection: "close" };
    const call = (path, body, headers = {}) => fetch(base + path, {
      method: "POST", headers: { ...jsonHeaders, ...headers }, body: JSON.stringify(body),
    });
    const signIn = await call("/api/local/sign-in", { token });
    assert.equal(signIn.status, 200);
    const cookie = signIn.headers.get("set-cookie").split(";")[0];
    const session = await fetch(base + "/api/local/session", { headers: { Cookie: cookie, Connection: "close" } });
    assert.equal(session.status, 200);
    const { profile } = await session.json();
    const browser = { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile };
    const ui = async body => {
      const response = await call("/api/studio", body, browser);
      assert.equal(response.status, 200);
      return response.json();
    };
    const grant = await ui({ action: "connect", label: "Native job fixture", writable: true });
    const mcp = async (name, args = {}) => {
      const reply = await call("/api/mcp", {
        jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args },
      }, { Authorization: "Bearer " + grant.token });
      assert.equal(reply.status, 200);
      const envelope = await reply.json();
      assert.equal(envelope.result?.isError, false);
      return envelope.result.structuredContent;
    };
    const { DB } = state.env;
    const owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
    const original = await snapshot(DB, owner);
    assert.equal(original.revision, 0);
    const module = Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]).toString("base64");
    const publish = (job, path, pause) => {
      const entered = Promise.withResolvers();
      const resume = Promise.withResolvers();
      gates.push(resume);
      const db = {
        ...DB,
        async batch(statements) {
          if (pause === "before") {
            entered.resolve();
            await resume.promise;
          }
          const results = await DB.batch(statements, job.signal,
            write => job.publishWorkspace(original.revision, write));
          if (pause === "after") {
            entered.resolve();
            await resume.promise;
          }
          return results;
        },
      };
      return {
        entered: entered.promise,
        resume: resume.resolve,
        written: commit(db, owner, { ...original, artifacts: { [path]: module } }),
      };
    };

    const stopped = [];
    const teardown = Promise.withResolvers();
    gates.push(teardown);
    const early = nativeJob("early", id => {
      stopped.push(id);
      return teardown.promise;
    }, () => true);
    const late = nativeJob("late", id => { stopped.push(id); return true; }, () => true);
    const pending = publish(early, "cancelled.wasm", "before");
    await pending.entered;
    const denied = assert.rejects(pending.written, { name: "AbortError" });
    const cancellation = early.cancel();
    assert.equal(early.cancel(), cancellation);
    assert.equal(early.result, cancellation);
    let settled = false;
    cancellation.then(() => { settled = true; });
    pending.resume();
    await denied;
    assert.equal(settled, false);
    assert.deepEqual(stopped, ["early"]);
    assert.equal(late.signal.aborted, false);
    assert.deepEqual(await snapshot(DB, owner), original);
    assert.equal((await mcp("list_files")).revision, 0);
    const cancelledDisk = await ui({ action: "workspace" });
    assert.equal(cancelledDisk.revision, 0);
    assert.deepEqual(cancelledDisk.artifacts, {});
    teardown.resolve(true);
    const cancelled = await cancellation;
    assert.deepEqual(cancelled, { jobId: "early", status: "cancelled" });
    assert.equal(await early.cancel(), cancelled);

    const finished = publish(late, "approved.wasm", "after");
    await finished.entered;
    assert.equal((await snapshot(DB, owner)).revision, 1);
    const success = await late.cancel();
    assert.deepEqual(success, { jobId: "late", status: "succeeded", revision: 1 });
    assert.equal(await late.cancel(), success);
    assert.equal(late.signal.aborted, false);
    assert.deepEqual(stopped, ["early"]);
    finished.resume();
    assert.deepEqual(await finished.written, { revision: 1 });

    const stale = nativeJob("stale", id => { stopped.push(id); return true; }, () => true);
    await assert.rejects(publish(stale, "stale.wasm").written, /Disk changed/);
    const staleReceipt = await stale.result;
    assert.deepEqual(staleReceipt, { jobId: "stale", status: "failed", reason: "stale_workspace" });
    assert.equal(await stale.cancel(), staleReceipt);
    assert.deepEqual(stopped, ["early"]);
    assert.deepEqual((await ui({ action: "download", path: "approved.wasm", revision: 1 })).bytes, module);

    const recovery = await mcp("write_source", { path: "recovery.wat", revision: 1, source: "(module)" });
    assert.equal(recovery.revision, 2);
    const workspace = await ui({ action: "workspace" });
    assert.equal(workspace.revision, 2);
    assert.equal(workspace.files["recovery.wat"], "(module)");
    assert.deepEqual(workspace.artifacts, { "approved.wasm": module });
    const reopened = openState(statePath);
    try {
      assert.equal((await snapshot(reopened.env.DB, owner)).revision, 2);
      assert.deepEqual((await snapshot(reopened.env.DB, owner)).artifacts, { "approved.wasm": module });
    } finally { reopened.database.close(); }
  } finally {
    for (const gate of gates) gate.resolve(false);
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    state.database.close();
    rmSync(root, { force: true, recursive: true });
  }
});

test("a native job does not report cancellation until teardown is confirmed", async () => {
  const calls = [];
  for (const [id, stop] of [
    ["throws", () => { throw Error("synthetic stop failure"); }],
    ["unconfirmed", () => false],
  ]) {
    const job = nativeJob(id, jobId => { calls.push(jobId); return stop(); });
    const cancellation = job.cancel();
    assert.equal(job.cancel(), cancellation);
    assert.deepEqual(await cancellation, { jobId: id, status: "failed", reason: "teardown_unconfirmed" });
    assert.equal(await job.cancel(), await cancellation);
  }
  assert.deepEqual(calls, ["throws", "unconfirmed"]);
});

test("local native job IDs reauthorize the starting session or grant and pin the workspace", async () => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-job-registry-"));
  const statePath = join(root, "state");
  const token = initialize(statePath);
  const state = openState(statePath);
  const { DB } = state.env;
  const jobs = localJobs({ ...state, origin });
  const owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
  const profile = await digest("profile:" + owner);
  const login = () => state.auth.login(token, origin).cookie.split(";")[0];
  const browser = (cookie, extra = {}) => new Request(origin + "/api/studio", {
    method: "POST",
    headers: { Host: new URL(origin).host, Origin: origin, Cookie: cookie,
      "X-Watt-Studio": "1", "X-Watt-Profile": profile, ...extra },
  });
  const grant = (writable, grantOwner = owner) =>
    issue(DB, grantOwner, origin + "/api/mcp", "Registry fixture", writable);
  const mcp = (bearer, extra = {}) => new Request(origin + "/api/mcp", {
    method: "POST",
    headers: { Host: new URL(origin).host, Authorization: "Bearer " + bearer.token, ...extra },
  });
  const stop = () => true;
  const publish = async (publication, path) => {
    const writer = { ...DB, batch: statements => DB.batch(statements, publication.signal, publication.publish) };
    const disk = await snapshot(writer, owner);
    disk.files[path] = "(module)";
    return commit(writer, owner, disk);
  };
  try {
    const cookie = login();
    const ui = browser(cookie);
    const anotherSession = browser(login());
    const writable = await grant(true);
    const readOnly = await grant(false);
    const outsider = await grant(true, "local:" + "f".repeat(64));
    const forged = browser("", { "oai-authenticated-user-id": owner, "x-forwarded-user": owner });
    const waiting = Promise.withResolvers();
    const release = Promise.withResolvers();
    const calls = [];
    const fromUI = await jobs.start(ui, { revision: 0, writesWorkspace: true, canPublish: () => true, stopAndReap: id => {
      calls.push(id);
      waiting.resolve();
      return release.promise;
    } });
    const fromMcp = await jobs.start(mcp(readOnly), { revision: 0, stopAndReap: stop });
    assert.match(fromUI.jobId, /^[0-9a-f]{64}$/);
    assert.match(fromMcp.jobId, /^[0-9a-f]{64}$/);
    assert.notEqual(fromUI.jobId, fromMcp.jobId);
    assert.equal(fromUI.owner, owner);
    assert.deepEqual(fromUI.snapshot, { revision: 0, identity: "initial" });
    assert.deepEqual(await jobs.status(ui, fromUI.jobId), { jobId: fromUI.jobId, status: "pending" });
    const inSessionMcp = new Request(origin + "/mcp", { method: "POST", headers: ui.headers });
    assert.deepEqual(await jobs.status(inSessionMcp, fromUI.jobId), { jobId: fromUI.jobId, status: "pending" });
    assert.deepEqual(await jobs.status(mcp(readOnly), fromMcp.jobId), { jobId: fromMcp.jobId, status: "pending" });
    assert.equal(await jobs.publication(mcp(readOnly), fromMcp.jobId), null);
    assert.equal(await jobs.start(mcp(readOnly), { revision: 0, writesWorkspace: true, canPublish: () => true, stopAndReap: stop }), null);
    assert.equal(await jobs.start(mcp(writable), { revision: 1, stopAndReap: stop }), null);
    assert.equal(await jobs.start(forged, { revision: 0, stopAndReap: stop }), null);
    for (const [request, id] of [
      [forged, fromUI.jobId], [anotherSession, fromUI.jobId], [mcp(writable), fromUI.jobId],
      [mcp(outsider), fromMcp.jobId], [mcp(writable), fromMcp.jobId], [ui, fromMcp.jobId],
      [mcp(readOnly, { Origin: "https://foreign.invalid" }), fromMcp.jobId], [ui, "unknown"],
    ]) {
      assert.equal(await jobs.status(request, id), null);
      assert.equal(await jobs.cancel(request, id), null);
    }

    const cancelling = jobs.cancel(ui, fromUI.jobId);
    await waiting.promise;
    const duplicate = jobs.cancel(ui, fromUI.jobId);
    assert.deepEqual(await jobs.status(ui, fromUI.jobId), { jobId: fromUI.jobId, status: "cancelling" });
    release.resolve(true);
    const cancelled = await cancelling;
    assert.deepEqual(cancelled, { jobId: fromUI.jobId, status: "cancelled" });
    assert.equal(await duplicate, cancelled);
    assert.equal(await jobs.cancel(ui, fromUI.jobId), cancelled);
    assert.deepEqual(calls, [fromUI.jobId]);
    state.auth.logout(ui.headers, origin);
    assert.equal(await jobs.status(ui, fromUI.jobId), null);
    assert.equal(await jobs.cancel(ui, fromUI.jobId), null);

    const expired = await grant(true);
    const revoked = await grant(true);
    const expiring = await jobs.start(mcp(expired), { revision: 0, writesWorkspace: true, canPublish: () => true, stopAndReap: stop });
    const revoking = await jobs.start(mcp(revoked), { revision: 0, writesWorkspace: true, canPublish: () => true, stopAndReap: stop });
    const revokedHandle = await jobs.publication(mcp(revoked), revoking.jobId);
    state.database.prepare("UPDATE grants SET expires=0 WHERE id=?").run(expired.id);
    // Revoke through the shared local Studio service, using another live session.
    const handler = localHandler({ origin, ...state, modules: {}, publicRoot: root });
    const response = await handler(new Request(anotherSession, {
      headers: { Host: new URL(origin).host, Origin: origin, Cookie: anotherSession.headers.get("cookie"),
        "X-Watt-Studio": "1", "X-Watt-Profile": profile, "Content-Type": "application/json" },
      body: JSON.stringify({ action: "disconnect", id: revoked.id }),
    }));
    assert.equal(response.status, 200);
    for (const [request, id] of [[mcp(expired), expiring.jobId], [mcp(revoked), revoking.jobId]]) {
      assert.equal(await jobs.status(request, id), null);
      assert.equal(await jobs.cancel(request, id), null);
      assert.equal(await jobs.publication(request, id), null);
    }
    assert.equal(expiring.signal.aborted, false);
    assert.equal(revoking.signal.aborted, false);
    await assert.rejects(publish(revokedHandle, "revoked.wat"), /credential is no longer authorized/);
    assert.equal((await snapshot(DB, owner)).revision, 0);

    const replaced = await grant(true);
    const previousGrant = await jobs.start(mcp(replaced), { revision: 0, stopAndReap: stop });
    // The local API never reuses a token. Even a storage replacement of the
    // grant under the same token must remain distinct from the original job.
    state.database.prepare("UPDATE grants SET id=? WHERE id=?").run("replacement-grant", replaced.id);
    assert.equal(await jobs.status(mcp(replaced), previousGrant.jobId), null);
    assert.equal(await jobs.cancel(mcp(replaced), previousGrant.jobId), null);

    const put = async name => {
      const disk = await snapshot(DB, owner);
      disk.files[name] = "(module)";
      return commit(DB, owner, disk);
    };
    assert.deepEqual(await put("first.wat"), { revision: 1 });
    const stale = await jobs.start(anotherSession, { revision: 1, writesWorkspace: true, canPublish: () => true, stopAndReap: stop });
    const staleHandle = await jobs.publication(anotherSession, stale.jobId);
    assert.deepEqual(staleHandle.snapshot, stale.snapshot);
    const cancellable = await jobs.start(anotherSession, { revision: 1, writesWorkspace: true, canPublish: () => true, stopAndReap: stop });
    state.database.exec("DELETE FROM disk_parts; DELETE FROM disks");
    assert.deepEqual(await put("replacement.wat"), { revision: 1 });
    await assert.rejects(publish(staleHandle, "stale.wat"), /snapshot changed before publication/);
    const staleReceipt = await stale.result;
    assert.deepEqual(staleReceipt, { jobId: stale.jobId, status: "failed", reason: "stale_workspace" });
    assert.equal(await jobs.publication(anotherSession, stale.jobId), null);
    assert.equal(await jobs.status(anotherSession, stale.jobId), staleReceipt);
    assert.equal((await snapshot(DB, owner)).revision, 1);
    assert.deepEqual(await jobs.cancel(anotherSession, cancellable.jobId),
      { jobId: cancellable.jobId, status: "cancelled" });

    const current = await jobs.start(mcp(writable), { revision: 1, writesWorkspace: true, canPublish: () => true, stopAndReap: id => {
      calls.push(id);
      return true;
    } });
    assert.notEqual(current.snapshot.identity, stale.snapshot.identity);
    const publication = await jobs.publication(mcp(writable), current.jobId);
    assert.deepEqual(publication.snapshot, current.snapshot);
    assert.deepEqual(await publish(publication, "approved.wat"), { revision: 2 });
    const completed = await jobs.status(mcp(writable), current.jobId);
    assert.deepEqual(completed, { jobId: current.jobId, status: "succeeded", revision: 2 });
    assert.equal(await jobs.cancel(mcp(writable), current.jobId), completed);
    assert.equal(await jobs.cancel(mcp(writable), current.jobId), completed);
    assert.deepEqual(calls, [fromUI.jobId]);
  } finally {
    state.database.close();
    rmSync(root, { force: true, recursive: true });
  }
});

test("owned local workspace publication always settles without widening job authority", async t => {
  const root = mkdtempSync(join(tmpdir(), "watt-local-job-publication-"));
  const statePath = join(root, "state");
  const token = initialize(statePath);
  const state = openState(statePath);
  t.after(() => {
    state.database.close();
    rmSync(root, { force: true, recursive: true });
  });
  const { DB } = state.env;
  const jobs = localJobs({ ...state, origin });
  const owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
  const session = () => state.auth.login(token, origin).cookie.split(";")[0];
  const cookie = session();
  const ui = (signal, sessionCookie = cookie) => new Request(origin + "/mcp", {
    method: "POST", headers: { Host: new URL(origin).host, Cookie: sessionCookie }, signal,
  });
  const grant = await issue(DB, owner, origin + "/api/mcp", "Writer", true);
  const mcp = new Request(origin + "/api/mcp", {
    method: "POST", headers: { Host: new URL(origin).host, Authorization: "Bearer " + grant.token },
  });
  const stops = [];
  const start = (request, revision = 0, writesWorkspace = true) => jobs.start(request, {
    revision, writesWorkspace, canPublish: () => true,
    stopAndReap: id => { stops.push(id); return true; },
  });
  const currentDisk = () => snapshot(DB, owner);
  const stage = async (gate, name) => {
    const writer = { ...DB, batch: statements => DB.batch(statements, gate.signal, gate.publish) };
    const disk = await snapshot(writer, owner);
    disk.files[name] = "(module)";
    return () => commit(writer, owner, disk);
  };
  const failed = async (handle, work, reason) => {
    const receipt = await handle.publishWorkspace(work);
    assert.deepEqual(receipt, { jobId: handle.jobId, status: "failed", reason });
    assert.equal(await handle.result, receipt);
    assert.equal(await handle.cancel(), receipt);
    assert.equal(await handle.publishWorkspace(() => assert.fail("ran twice")), receipt);
  };

  const revoked = await start(mcp);
  state.database.prepare("DELETE FROM grants WHERE id=?").run(grant.id);
  assert.equal(await jobs.publication(mcp, revoked.jobId), null);
  assert.equal(await jobs.cancel(mcp, revoked.jobId), null);
  assert.equal(revoked.signal.aborted, false);
  await failed(revoked, () => assert.fail("staged revoked write"), "authorization_changed");

  const readOnly = await start(ui(), 0, false);
  assert.equal(readOnly.publishWorkspace, undefined);
  assert.equal(await jobs.publication(ui(), readOnly.jobId), null);
  await readOnly.cancel();

  const disconnected = new AbortController();
  const interrupted = await start(ui(disconnected.signal));
  assert.equal(await jobs.publication(ui(undefined, session()), interrupted.jobId), null);
  assert.equal(interrupted.signal.aborted, false);
  let writeError;
  const cancelled = await interrupted.publishWorkspace(async gate => {
    const commit = await stage(gate, "interrupted.wat");
    disconnected.abort();
    try { await commit(); } catch (error) { writeError = error; }
  });
  assert.match(writeError?.message ?? "", /request disconnected/);
  assert.deepEqual(cancelled, { jobId: interrupted.jobId, status: "cancelled" });
  assert.equal(await jobs.cancel(ui(), interrupted.jobId), cancelled);
  assert.equal((await currentDisk()).revision, 0);

  const dropped = await start(ui());
  await failed(dropped, () => {}, "workspace_write_failed");
  const errored = await start(ui());
  await failed(errored, () => { throw Error("private staging failure"); }, "workspace_write_failed");

  const stale = await start(ui());
  const writer = await start(ui());
  const ready = Promise.withResolvers();
  const resume = Promise.withResolvers();
  let committed;
  const success = writer.publishWorkspace(async gate => {
    const commit = await stage(gate, "success.wat");
    ready.resolve();
    await resume.promise;
    committed = await commit();
    throw Error("post-commit cleanup failure");
  });
  await ready.promise;
  let repeated = false;
  const duplicate = writer.publishWorkspace(() => { repeated = true; });
  resume.resolve();
  const receipt = await success;
  assert.equal(await duplicate, receipt);
  assert.equal(repeated, false);
  assert.deepEqual(committed, { revision: 1 });
  assert.deepEqual(receipt, { jobId: writer.jobId, status: "succeeded", revision: 1 });
  assert.equal(await jobs.cancel(ui(), writer.jobId), receipt);

  assert.equal(await jobs.publication(ui(), stale.jobId), null);
  await failed(stale, () => assert.fail("staged stale write"), "stale_workspace");
  const disk = await currentDisk();
  assert.equal(disk.revision, 1);
  assert.equal(disk.files["success.wat"], "(module)");
  assert.equal(Object.hasOwn(disk.files, "interrupted.wat"), false);
  assert.deepEqual(stops, [revoked, readOnly, interrupted, dropped, errored, stale].map(job => job.jobId));
});
