import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import { request as httpRequest } from "node:http";
import { DatabaseSync } from "node:sqlite";
import { d1, migrate } from "./database.mjs";
import { initialize, openState, listener } from "./server.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { localHandler } from "./handler.mjs";
import { serve } from "../site/worker/service.mjs";
import { digest } from "../site/worker/access.mjs";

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
  let dispatch = localHandler({ origin, ...state, modules: {}, publicRoot });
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
    dispatch = localHandler({ origin, ...state, modules: {}, publicRoot });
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
    const { cookie } = auth.login(token);
    const head = new Headers({ Cookie: cookie.split(";")[0] });
    assert(auth.session(head));
    assert.equal(auth.session(new Headers({ Cookie: head.get("Cookie") + "; " + head.get("Cookie") })), null);
    clock += 86_400_000;
    assert.equal(auth.session(head), null);
    for (let i = 0; i < 10; i++) assert.deepEqual(auth.login("invalid"), {});
    assert.deepEqual(auth.login(token), { limited: true });
    clock += 60_000;
    assert(auth.login(token).cookie);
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
