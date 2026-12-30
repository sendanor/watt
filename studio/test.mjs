import { checkGrowth } from "../tests/profile-growth.mjs";
import { shell as runShell } from "./site/worker/shell.mjs";
import { collectCounters, encodeProfile } from "./site/worker/pprof.mjs";
import { createHash } from "node:crypto";
import { benchmark } from "./site/worker/benchmark.mjs";
import { sources, folders, group, search } from "./site/worker/library.mjs";
import { pathToFileURL } from "node:url";
import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { resolve, dirname } from "node:path";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync, readFileSync as read } from "node:fs";
import { digest, allowed } from "./site/worker/access.mjs";
import { commit, snapshot, operate, projectSources } from "./site/worker/disk.mjs";
import { serve } from "./site/worker/service.mjs";
import { ask, candidate, compile, executeWasi, invoke, stripCustom, wasiDiagnostic } from "./site/worker/wasm.mjs";
import { build, buildWithOrigin, dispatch, encode } from "./site/worker/toolset.mjs";
import { seal, requestText } from "./site/worker/settings.mjs";

const dir = process.argv[2] ?? "target/sites/watt-studio";
const modules = Object.fromEntries(
  ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"].map(
    (name) => [
      name,
      new WebAssembly.Module(read(dir + "/worker/" + name + ".wasm")),
    ],
  ),
);
modules.reviewFindings = (await import(pathToFileURL(dir + "/worker/evidence.mjs"))).reviewFindings;
modules.compilerBytes = read(dir + "/worker/compiler.wasm");
modules.sourceBytes = read(dir + "/worker/source.wasm");
modules.editorBytes = read(dir + "/worker/editor.wasm");
modules.catalog = (
  await import(pathToFileURL(dir + "/worker/catalog.mjs").href)
).default;
const db = new DatabaseSync(":memory:");
db.exec(
  read(
    new URL("./site/drizzle/0000_married_energizer.sql", import.meta.url),
    "utf8",
  ),
);
db.exec(
  read(
    new URL("./site/drizzle/0001_loose_caretaker.sql", import.meta.url),
    "utf8",
  ),
);
db.exec(
  read(
    new URL("./site/drizzle/0002_busy_morbius.sql", import.meta.url),
    "utf8",
  ),
);
db.exec(read(new URL("./site/drizzle/0003_disk_parts.sql", import.meta.url), "utf8"));
db.exec(read(new URL("./site/drizzle/0004_assistant_threads.sql", import.meta.url), "utf8"));

// Inspect the stored representation before expanding copy references.
function storedDisk(owner) {
  const head = JSON.parse(db.prepare("SELECT files FROM disks WHERE owner=?").get(owner).files);
  if (head.layout !== 2) return head;
  const disk = { files: {}, artifacts: {}, directories: head.directories };
  if (head.pin) disk.toolset = { ...head.pin };
  for (const {path, body} of db.prepare("SELECT path,body FROM disk_parts WHERE owner=?").all(owner)) {
    if (path === "tools") disk.toolset = JSON.parse(body);
    else if (path.startsWith("t/")) disk.toolset[path.slice(2)] = JSON.parse(body);
    else if (path.startsWith("a/")) disk.artifacts[path.slice(2)] = JSON.parse(body);
    else disk.files[path.slice(2)] = body;
  }
  return disk;
}
// Give each case its own quota window. Calls within a case still use the
// normal per-owner and site-wide reservations in the test database.
beforeEach(() => db.exec("DELETE FROM limits"));
const env = {
  WATT_SETTINGS_KEY: "01".repeat(32),
  DB: {
    async batch(statements) {
      db.exec("BEGIN");
      try {
        const results = statements.map(stmt => stmt.run());
        db.exec("COMMIT");
        return results;
      } catch (error) {
        db.exec("ROLLBACK");
        throw error;
      }
    },
    prepare(sql) {
      const stmt = db.prepare(sql);
      return {
        bind(...args) {
          return {
            first: () => stmt.get(...args),
            all: () => ({ results: stmt.all(...args) }),
            run: () => ({ meta: stmt.run(...args) }),
          };
        },
      };
    },
  },
};
async function post(
  data,
  user = "alice",
  endpoint = "/api/studio",
  headers = {},
  localIdentity,
) {
  const origin = "https://studio.test";
  const req = new Request(origin + endpoint, {
    method: "POST",
    headers: {
      "X-Watt-Studio": "1",
      "X-Watt-Profile": await digest("profile:" + user),
      origin,
      "Content-Type": "application/json",
      "oai-authenticated-user-id": user,
      ...headers,
    },
    body: JSON.stringify(data),
  });
  const response = await serve(req, env, modules, localIdentity);
  if (response.status === 202) return null;
  assert.equal(response.headers.get("cache-control"), "private, no-store");
  return response.json();
}
const rpc = (method, params, user) =>
  post({ jsonrpc: "2.0", id: 1, method, params }, user, "/mcp");
const tool = async (name, args = {}, user) =>
  (await rpc("tools/call", { name, arguments: args }, user)).result;

import { assistantQA } from "./assistant-qa.mjs";
assistantQA({ post, rpc, env });

test("require identity and same origin, keep MCP away from secrets and disk deletion", async () => {
  assert((await post({ action: "workspace" }, "")).error);
  assert(
    (
      await post({ action: "workspace" }, "alice", undefined, {
        origin: "https://other.test",
      })
    ).error,
  );
  assert((await rpc("tools/call", { name: "list_files" }, "")).error);
  assert(
    (await rpc("server/discover")).result.supportedVersions.includes(
      "2026-07-28",
    ),
  );
  assert.deepEqual(
    (await rpc("tools/list")).result.tools.map((t) => t.name),
    [
      "list_files",
      "read_source",
      "review",
      "query",
      "write_source",
      "build",
      "test",
      "run",
      "mkdir",
      "rmdir",
    ],
  );
  for (const name of [
    "configure",
    "models",
    "select_model",
    "forget",
    "ask",
    "delete_source",
    "workspace",
  ])
    assert((await rpc("tools/call", { name })).error);
  assert(
    (
      await rpc("tools/call", {
        name: "list_files",
        arguments: { owner: "bob" },
      })
    ).error,
  );
  assert((await tool("read_source", { path: "../file.watt" })).isError);
  assert.equal(
    (await post({ source: "x".repeat(400001) })).error,
    "Request too large.",
  );
  assert.equal(
    (
      await post({
        action: "install",
        entries: [["too.watt", "x".repeat(2_000_000)]],
      })
    ).error,
    "Request too large.",
  );
  assert.equal(
    (
      await post(
        { action: "install", source: "x".repeat(400001) },
        "alice",
        "/mcp",
      )
    ).error,
    "Request too large.",
  );
});

test("local MCP check uses Studio validation and keeps Sites tools unchanged", async () => {
  const owner = "local-mcp-check";
  const studio = (data) => post(data, owner, "/api/studio", {}, { owner });
  const path = "main.watt";
  const valid = '(module (func (export "main") (result i32) unreachable))';
  const invalidPath = "broken.watt";
  const invalid = "(module (func (result i32) i64.const 1))";
  assert.equal((await studio({ action: "write_source", path, source: valid, revision: 0 })).revision, 1);
  assert.equal((await studio({ action: "write_source", path: invalidPath, source: invalid, revision: 1 })).revision, 2);
  const grant = await studio({ action: "connect", label: "Check fixture", writable: false });
  // External MCP uses the bearer owner, without a browser session.
  const call = (method, params) => post(
    { jsonrpc: "2.0", id: 1, method, params }, owner, "/api/mcp",
    { Authorization: "Bearer " + grant.token }, { owner: null },
  );
  const callCheck = (args) => call("tools/call", { name: "check", arguments: args });
  const tools = (await call("tools/list")).result.tools;
  const check = tools.find((entry) => entry.name === "check");
  assert.deepEqual(check.inputSchema.required, ["path"]);
  assert.deepEqual(check.annotations, { readOnlyHint: true, destructiveHint: false, openWorldHint: false });
  assert(!tools.some((entry) => entry.name === "write_source"));
  assert.equal((await callCheck({})).error.code, -32602);
  assert.equal((await callCheck({ path, revision: 1 })).error.code, -32602);

  const before = storedDisk(owner);
  const checked = (await callCheck({ path })).result;
  assert.equal(checked.isError, false);
  assert.deepEqual(checked.structuredContent, await studio({ action: "check", path, revision: 2 }));
  assert.match(checked.structuredContent.output, /^OK · \d+ bytes$/);
  assert.deepEqual(Object.keys(checked.structuredContent).sort(), ["output", "passed"]);
  const failed = (await callCheck({ path: invalidPath })).result;
  assert.equal(failed.isError, true);
  assert.match(failed.content[0].text, /^TYPE_MISMATCH: broken\.watt: compiler: invalid or unsupported source near byte \d+$/);
  assert.equal((await studio({ action: "check", path: invalidPath, revision: 2 })).error, "Wasm execution failed.");
  assert.equal((await callCheck({ path: "../outside.watt" })).result.isError, true);
  assert.deepEqual(storedDisk(owner), before);
  assert.equal((await studio({ action: "workspace" })).revision, 2);
  const bucket = "compute:day:user:" + await digest("limits:" + owner);
  assert.equal(db.prepare("SELECT used FROM limits WHERE bucket=?").get(bucket).used, 5);
  assert(!(await rpc("tools/list", {}, owner)).result.tools.some((entry) => entry.name === "check"));
  assert.equal((await rpc("tools/call", { name: "check", arguments: { path } }, owner)).error.code, -32602);
  const siteBearer = await post({ jsonrpc: "2.0", id: 1, method: "tools/list" }, owner, "/api/mcp",
    { Authorization: "Bearer " + grant.token });
  assert(!siteBearer.result.tools.some((entry) => entry.name === "check"));
  assert.equal((await studio({ action: "disconnect", id: grant.id })).connected, false);
  assert.equal((await callCheck({ path })).error, "Missing or expired MCP token.");
});

test("MCP and editor share one revisioned disk per user", async () => {
  const path = "main.watt";
  assert.equal((await tool("run", { path })).structuredContent.output, "144");
  assert.equal(
    (await tool("run", { path, call: "square -7" })).structuredContent.output,
    "49",
  );
  assert.match(
    (await tool("test", { path })).structuredContent.output,
    /PASS test_square#2/,
  );
  const build = (await tool("build", { path })).structuredContent;
  assert(WebAssembly.validate(Buffer.from(build.wasm, "base64")));
  const source = '(module (func (export "main") (result i32) i32.const 77))';
  assert.equal(
    (await tool("write_source", { path, source, revision: 0 }))
      .structuredContent.revision,
    1,
  );
  assert.equal((await post({ action: "workspace" })).files[path], source);
  assert.equal(
    (await tool("read_source", { path })).structuredContent.source,
    source,
  );
  assert.equal(
    (await tool("run", { path }, "bob")).structuredContent.output,
    "144",
  );
  assert(
    (await post({ action: "write_source", path, source, revision: 0 })).error,
  );
  assert.equal(
    (await post({ action: "copy_source", path, to: "copy.watt", revision: 1 }))
      .revision,
    2,
  );
  assert.equal(
    (
      await post({
        action: "move_source",
        path: "copy.watt",
        to: "sub/x.watt",
        revision: 2,
      })
    ).revision,
    3,
  );
  assert.equal(
    (await post({ action: "delete_source", path: "sub/x.watt", revision: 3 }))
      .revision,
    4,
  );
  assert.equal((await tool("list_files")).structuredContent.revision, 4);
  const large = await tool("write_source", { path, source: "x".repeat(327681), revision: 4 });
  assert.equal(large.structuredContent.revision, 5);
  const overflow = await tool("write_source", { path, source: "x".repeat(1_999_800), revision: 5 });
  assert(overflow.isError);
  assert.match(overflow.content[0].text, /Disk limit/);
  assert.equal((await tool("list_files")).structuredContent.revision, 5);
});

test("broken input, traps, fuel exhaustion, wrong answers and guest imports fail closed", async () => {
  const path = "bad.watt";
  for (const [source, name] of [
    ["(module", "build"],
    [
      '(module (func (export "main") (result i32) (test (args) (expect 1)) i32.const 0))',
      "test",
    ],
    ['(module (func (export "main") unreachable))', "run"],
    ['(module (func (export "main") (loop $again (br $again))))', "run"],
    [
      '(module (import "evil" "command" (func $x)) (func (export "main") call $x))',
      "run",
    ],
  ]) {
    const { revision } = await post({ action: "workspace" });
    assert(
      (await tool("write_source", { path, source, revision }))
        .structuredContent,
    );
    assert.equal((await tool(name, { path })).isError, true);
  }
});

test("bind ciphertext to owner, model and deployment and never return the key", async () => {
  const key = "sk-" + "synthetic-".repeat(3),
    model = "example.model";
  assert(
    (await post({ action: "configure", accepted: true, model, key: "invalid" }))
      .error,
  );
  assert((await post({ action: "configure", model, key })).error);
  assert.deepEqual(
    await post({ action: "configure", accepted: true, model, key }),
    {
      configured: true,
    },
  );
  const row = db.prepare("SELECT * FROM credentials").get();
  assert(!row.envelope.includes(key));
  assert.notEqual(
    await seal(env.WATT_SETTINGS_KEY, "alice", model, key),
    row.envelope,
  );
  const workspace = await post({ action: "workspace" });
  assert.equal(workspace.model, model);
  assert(!JSON.stringify(workspace).includes(key));
  assert.equal((await post({ action: "workspace" }, "bob")).model, null);
  const response = async (url, options) => {
    assert.equal(url, "https://api.openai.com/v1/responses");
    assert.equal(options.headers.Authorization, "Bearer " + key);
    assert(!options.body.includes(key));
    assert.equal(options.redirect, "error");
    return Response.json({
      status: "completed",
      output: [
        {
          type: "message",
          role: "assistant",
          content: [{ type: "output_text", text: "42" }],
        },
      ],
    });
  };
  const call = (owner, config, secret = env.WATT_SETTINGS_KEY) =>
    requestText(secret, owner, config, "test", response);
  assert.equal(await call("alice", row), "42");
  await assert.rejects(call("bob", row));
  await assert.rejects(call("alice", { ...row, model: "other" }));
  await assert.rejects(call("alice", row, "ab".repeat(32)));
  await assert.rejects(
    call("alice", { ...row, envelope: row.envelope.slice(0, -4) + "AAAA" }),
  );
  const original = globalThis.fetch;
  try {
    globalThis.fetch = response;
    assert.deepEqual(await post({ action: "ask", question: "6 * 7?" }), {
      output: "42",
    });
    assert((await post({ action: "ask", question: "test" }, "bob")).error);
    globalThis.fetch = async () => new Response(key, { status: 401 });
    const failed = await post({ action: "ask", question: "test" });
    assert(failed.error && !failed.error.includes(key));
  } finally {
    globalThis.fetch = original;
  }
  await assert.rejects(ask(modules.ask, "x".repeat(8193), response));
  assert.deepEqual(await post({ action: "forget" }), { configured: false });
  assert.equal(db.prepare("SELECT count(*) AS n FROM credentials").get().n, 0);
});

test("external MCP tokens expire, stay scoped to the issuer and can be revoked", async () => {
  const api = (token, method = "tools/list", params = {}) =>
    post({ jsonrpc: "2.0", id: 9, method, params }, "bob", "/api/mcp", {
      Authorization: "Bearer " + token,
    });
  assert((await api("bad")).error);
  const { token } = await post({ action: "connect", label: "Example" });
  assert(
    !JSON.stringify(db.prepare("SELECT * FROM grants").get()).includes(token),
  );
  assert(!JSON.stringify(await post({ action: "workspace" })).includes(token));
  assert.equal(
    (await api(token, "initialize")).result.protocolVersion,
    "2025-11-25",
  );
  assert.equal(await api(token, "notifications/initialized"), null);
  assert.deepEqual((await api(token, "ping")).result, {});
  assert(
    !(await api(token)).result.tools.some((t) => t.name === "write_source"),
  );
  const read = { name: "read_source", arguments: { path: "main.watt" } };
  const mine = (await api(token, "tools/call", read)).result.structuredContent;
  assert.equal(
    mine.source,
    (await post({ action: "workspace" })).files["main.watt"],
  );
  assert.notEqual(
    mine.source,
    (await post({ action: "workspace" }, "bob")).files["main.watt"],
  );
  const write = {
    name: "write_source",
    arguments: {
      ...read.arguments,
      source: mine.source,
      revision: mine.revision,
    },
  };
  assert((await api(token, "tools/call", write)).error);
  const next = await post({
    action: "connect",
    label: "Example",
    writable: true,
  });
  assert((await api(token)).result);
  assert((await api(next.token, "tools/call", write)).result.structuredContent);
  assert(
    (await api(next.token, "tools/call", { name: "ask", arguments: {} })).error,
  );
  await post({ action: "disconnect", id: next.id }, "bob");
  assert((await api(next.token)).result);
  await post({ action: "disconnect", id: next.id });
  assert((await api(next.token)).error);
  assert((await api(token)).result);
  const last = await post({ action: "connect", label: "Example" });
  db.exec("UPDATE grants SET expires=0");
  assert((await api(last.token)).error);
});

test("profile binding, erasure and account isolation", async () => {
  const user = "carol";
  assert(
    (
      await post({ action: "connect", label: "Example" }, user, undefined, {
        "X-Watt-Profile": await digest("profile:alice"),
      })
    ).error,
  );
  assert((await post({ action: "ask", question: "disabled" }, user)).error);
  const fresh = await post({ action: "workspace" }, user);
  assert.equal(fresh.model, null);
  assert.deepEqual(fresh.connections, []);
  await post(
    { action: "write_source", path: "new.watt", source: "hello", revision: 0 },
    user,
  );
  await post({ action: "connect", label: "Example" }, user);
  await post(
    {
      action: "configure",
      model: "demo",
      key: "sk-" + "a".repeat(36),
      accepted: true,
    },
    user,
  );
  assert((await post({ action: "erase" }, user)).error);
  assert((await post({ action: "erase", confirm: "ERASE" }, user)).erased);
  assert.deepEqual(await post({ action: "workspace" }, user), fresh);
  assert((await post({ action: "workspace" })).revision > 0);
});

test("atomic user and global quotas, with independent compute and AI windows", async (t) => {
  // The host and the test reservations must observe the same minute even
  // if the request loop crosses a real wall-clock boundary.
  t.mock.method(Date, "now", () => 120100);
  db.exec("DELETE FROM limits");
  const calls = await Promise.all(
    Array.from({ length: 6 }, () => allowed(env.DB, "a", "ai", 100)),
  );
  assert.equal(calls.filter(Boolean).length, 3);
  assert(await allowed(env.DB, "a", "ai", 60100));
  for (let i = 0; i < 30; i++)
    assert(await allowed(env.DB, "user" + i, "ai", 120100));
  assert(!(await allowed(env.DB, "other", "ai", 120100)));
  assert(await allowed(env.DB, "a", "compute", 120100));
  assert(await allowed(env.DB, "a", "ai", 86400001));
  db.exec("DELETE FROM limits");
  for (let i = 0; i < 90; i++)
    assert(await allowed(env.DB, "throttled", "general"));
  assert((await post({ action: "workspace" }, "throttled")).error);
  assert((await rpc("tools/call", { name: "list_files" }, "throttled")).error);
  assert((await post({ action: "forget" }, "throttled")).configured === false);
});

import { oauth, challenge } from "./site/worker/oauth.mjs";
test("ChatGPT and Claude OAuth consent, code binding, replay, origin and revocation", async () => {
  db.exec("DELETE FROM limits");
  const origin = "https://studio.test",
    resource = origin + "/api/mcp";
  const route = (path, body, user = "oauth-user", source = origin) =>
    oauth(
      new Request(origin + path, {
        method: body === undefined ? "GET" : "POST",
        headers: { origin: source, "oai-authenticated-user-id": user },
        body,
      }),
      env,
    );
  const metadata = await (
    await route("/.well-known/oauth-authorization-server")
  ).json();
  assert.equal(metadata.issuer, origin);
  assert.equal(
    (
      await (
        await route("/.well-known/oauth-protected-resource/api/mcp")
      ).json()
    ).resource,
    resource,
  );
  const register = (uri) =>
    route(
      "/oauth/register",
      JSON.stringify({
        redirect_uris: [uri],
        token_endpoint_auth_method: "none",
      }),
    );
  assert.equal((await register("https://example.net/return")).status, 400);
  assert.equal((await route("/oauth/register", "x".repeat(8193))).status, 400);
  assert.equal((await route("/oauth/other")).status, 400);
  for (const redirect_uri of [
    "https://chatgpt.com/connector_platform_oauth_redirect",
    "https://claude.ai/api/mcp/auth_callback",
  ]) {
    const { client_id } = await (await register(redirect_uri)).json();
    const code_verifier = "v".repeat(50);
    const params = {
      client_id,
      redirect_uri,
      resource,
      state: "state.value",
      response_type: "code",
      code_challenge_method: "S256",
      code_challenge: await challenge(code_verifier),
      scope: "watt.read watt.write",
    };
    const path = "/oauth/authorize?" + new URLSearchParams(params);
    const login = await route(path, undefined, "");
    assert.equal(login.status, 200);
    const page = await login.text();
    assert.ok(
      page.includes(
        "/signin-with-chatgpt?return_to=" + encodeURIComponent(path),
      ),
    );
    assert.ok(!page.includes('name="nonce"'));
    assert.equal((await route(path + "&state=x")).status, 400);
    assert.equal((await route(path.replace("S256", "plain"))).status, 400);
    assert.equal((await route(path.replace(client_id, "unknown"))).status, 400);
    const html = await (await route(path)).text();
    const nonce = html.match(/name="nonce" value="([a-f0-9]+)"/)[1];
    const form = new URLSearchParams({ nonce, decision: "allow", write: "on" });
    assert.equal((await route(path, form, "wrong")).status, 400);
    assert.equal(
      (await route(path, form, "oauth-user", "https://other.example")).status,
      400,
    );
    assert.equal(
      (await route(path.replace("state.value", "other"), form)).status,
      400,
    );
    const callback = new URL((await route(path, form)).headers.get("location"));
    assert.equal(callback.origin + callback.pathname, redirect_uri);
    assert.equal(callback.searchParams.get("iss"), origin);
    assert.equal(callback.searchParams.get("state"), params.state);
    assert.equal((await route(path, form)).status, 400);
    const code = callback.searchParams.get("code");
    const exchange = (extra) =>
      route(
        "/oauth/token",
        new URLSearchParams({
          client_id,
          redirect_uri,
          resource,
          code,
          code_verifier,
          grant_type: "authorization_code",
          ...extra,
        }),
      );
    assert.equal(
      (await exchange({ resource: "https://other.test/api/mcp" })).status,
      400,
    );
    assert.equal(
      (await exchange({ code_verifier: "z".repeat(50) })).status,
      400,
    );
    assert.equal((await exchange({ client_id: "other" })).status, 400);
    const { access_token, scope } = await (await exchange({})).json();
    assert.equal(scope, params.scope);
    assert.equal((await exchange({})).status, 400);
    const headers = { Authorization: "Bearer " + access_token };
    const msg = { jsonrpc: "2.0", method: "tools/list", id: 2 };
    assert(
      (await post(msg, "", "/api/mcp", headers)).result.tools.some(
        (t) => t.name === "write_source",
      ),
    );
    const other = await serve(
      new Request("https://different.test/api/mcp", {
        method: "POST",
        headers: { ...headers, "content-type": "application/json" },
        body: JSON.stringify(msg),
      }),
      env,
      modules,
    );
    assert.equal(other.status, 401);
    const { connections } = await post({ action: "workspace" }, "oauth-user");
    assert.equal(connections.length, 1);
    assert(!JSON.stringify(connections).includes(access_token));
    await post({ action: "disconnect", id: connections[0].id }, "oauth-user");
    assert((await post(msg, "", "/api/mcp", headers)).error);
  }
});

import {
  absolute,
  directory,
  entries,
  resolvePath,
} from "./site/worker/paths.mjs";

test("workspace directories survive reloads, respect revisions and stay within /home", async () => {
  const user = "folders";
  const act = (action, path, revision, extra = {}) =>
    post({ action, path, revision, ...extra }, user);
  db.prepare("INSERT INTO disks(owner,revision,files) VALUES(?,1,?)").run(
    user,
    JSON.stringify({ "legacy/main.watt": "(module)" }),
  );
  const before = await act("workspace");
  assert.deepEqual(before.directories, ["legacy"]);
  assert.deepEqual(entries(before, ""), ["legacy/"]);
  assert.deepEqual(entries(before, "legacy"), ["main.watt"]);
  assert.equal(absolute(directory(before, "", "legacy")), "/home/legacy");
  assert.equal(absolute(directory(before, "legacy", "../..")), "/home");
  assert.equal(directory(before, "legacy", "/"), "");
  assert.equal(
    resolvePath(before, "legacy", "./main.watt"),
    "legacy/main.watt",
  );
  assert.equal(
    resolvePath(before, "legacy", "/home/legacy/main.watt"),
    "legacy/main.watt",
  );
  for (const path of [
    "",
    "/etc",
    "missing",
    "missing/..",
    "legacy/main.watt/..",
  ])
    assert.throws(() => directory(before, "", path));
  for (const path of [
    "",
    "/",
    "..",
    "a/../b",
    "x/y",
    "legacy/main.watt",
    "legacy",
  ])
    assert((await act("mkdir", path, 1)).error);
  assert((await act("rmdir", "legacy", 1)).error);
  assert.deepEqual(await act("mkdir", "src", 1), { revision: 2 });
  assert((await act("rmdir", "src", 1)).error);
  assert.equal(
    (await tool("mkdir", { path: "src/lib", revision: 2 }, user))
      .structuredContent.revision,
    3,
  );
  assert((await act("rmdir", "src", 3)).error);
  assert.equal(
    (await act("copy_source", "legacy/main.watt", 3, { to: "src/lib/x.watt" }))
      .revision,
    4,
  );
  assert(
    (await act("write_source", "src/lib/x.watt/y.watt", 4, { source: "" }))
      .error,
  );
  assert.equal((await act("delete_source", "src/lib/x.watt", 4)).revision, 5);
  assert.deepEqual(
    (await tool("list_files", {}, user)).structuredContent.directories,
    ["legacy", "src", "src/lib"],
  );
  assert.equal(
    (await tool("rmdir", { path: "src/lib", revision: 5 }, user))
      .structuredContent.revision,
    6,
  );
  assert.equal((await act("rmdir", "src", 6)).revision, 7);
  assert((await act("rmdir", "src", 7)).error);
  assert.equal((await act("mkdir", "folder.watt", 7)).revision, 8);
  assert((await act("write_source", "folder.watt", 8, { source: "" })).error);
  const { token } = await act("connect", undefined, undefined, {
    label: "Reader",
  });
  for (const name of ["mkdir", "rmdir"]) {
    const reply = await post(
      {
        jsonrpc: "2.0",
        id: 9,
        method: "tools/call",
        params: { name, arguments: { revision: 8, path: "folder.watt" } },
      },
      "",
      "/api/mcp",
      { Authorization: "Bearer " + token },
    );
    assert.equal(reply.error.code, -32003);
  }
  assert.deepEqual(
    (await post({ action: "workspace" }, "another")).directories,
    [],
  );
});

test("preview, list and change a profile model without storing a preview key or disclosing a saved key", async () => {
  const user = "model-tester",
    key = "sk-" + "synthetic-".repeat(4);
  const act = (action, extra = {}) => post({ action, ...extra }, user);
  const original = globalThis.fetch;
  try {
    assert((await act("models")).error);
    assert((await act("select_model", { model: "other" })).error);
    let seen = 0;
    globalThis.fetch = async (url, options) => {
      assert.equal(url, "https://api.openai.com/v1/models");
      assert.equal(options.method, "GET");
      assert.equal(options.headers.Authorization, "Bearer " + key);
      assert.equal(options.redirect, "error");
      seen++;
      return Response.json({
        data: ["z", "a", "a", key, "bad id", "prefix" + key, "gpt-6.2-sol"].map(
          (id) => ({ id }),
        ),
      });
    };
    const catalog = { models: ["a", "gpt-6.2-sol", "z"] };
    assert.deepEqual(await act("models", { key }), catalog);
    assert.equal((await act("workspace")).model, null);
    assert((await act("configure", { key, accepted: true })).configured);
    assert.equal((await act("workspace")).model, "gpt-6.2-sol");
    assert.deepEqual(await act("models"), catalog);
    assert((await act("select_model", { model: key })).error);
    assert((await act("select_model", { model: "z" })).configured);
    assert.equal((await act("workspace")).model, "z");
    assert.deepEqual(await act("models"), catalog);
    assert.equal(seen, 3);
    globalThis.fetch = async () => new Response(key, { status: 403 });
    assert(!(await act("models")).error.includes(key));
    assert((await act("models", { key: "bad" })).error);
    assert((await act("forget")).configured === false);
    assert((await act("models")).error);
  } finally {
    globalThis.fetch = original;
  }
});

test("reject oversized provider replies and require a compiler artifact even on WASI exit 0", async () => {
  const key = "sk-" + "synthetic-".repeat(4);
  const model = "demo";
  const envelope = await seal(env.WATT_SETTINGS_KEY, "limit", model, key);
  await assert.rejects(
    requestText(
      env.WATT_SETTINGS_KEY,
      "limit",
      { model, envelope },
      "Hello",
      async () => new Response(new Uint8Array(1048577)),
    ),
    /Oversized reply/,
  );
  const path = "exit.watt";
  const source = `(module
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 1)
  (func $start (export "_start")
    (call $exit (i32.const 0))
    unreachable))
`;
  const stub = new WebAssembly.Module(
    compile(modules.compiler, { [path]: source }, path),
  );
  assert.throws(() => compile(stub, {}, path), /Compiler returned no module/);
});

test("compiler reports the first source byte and token beyond its shared arenas", () => {
  const path = "case.watt";
  const build = text => compile(modules.compiler, { [path]: text }, path);
  assert.throws(() => build("(module)".padEnd(983040)),
    /case\.watt: compiler: read needs at least 983040 source bytes \(limit 983039\) near byte 983039/);
  const program = "(module (distinct $T i32) (func $fill " + "nop ".repeat(131058) + "))";
  assert.throws(() => build(program),
    /case\.watt: compiler: scan needs at least 131070 tokens \(limit 131069\) near byte 524271/);
});

test("compiler report growth keeps WASI output handles and digest bytes intact", () => {
  const cases = Array.from({length: 800}, (_, i) =>
    `(test $${i}_${"x".repeat(145)} (args 1) (expect 1))`).join("\n");
  const source = `(module (func (export "id") (param i32) (result i32) ${cases} local.get 0))`;
  const files = {"case.watt": source};
  const outputs = ["suite.wasm", "module.wasm", "report.json"];
  const {writes} = executeWasi(modules.compiler, [
    "compiler.wasm", "test", "--emit-wasm", "case.watt", "-o", outputs[0],
    "--module", outputs[1], "--report", outputs[2],
  ], files, "", undefined, {outputs});
  const raw = writes.get("report.json");
  assert.ok(raw.length > 5 * 65536);
  const report = JSON.parse(new TextDecoder().decode(raw));
  assert.equal(report.tests.length, 800);
  const hash = data => createHash("sha256").update(data).digest("hex");
  assert.equal(report.suite_sha256, hash(writes.get("suite.wasm")));
  assert.equal(report.implementation_sha256, hash(writes.get("module.wasm")));
  assert.deepEqual(writes.get("module.wasm"), compile(modules.compiler, files, "case.watt"));
});

test("lookup hints cannot override active names, duplicate checks or shadowed labels", () => {
  // Aa and BB hash to the same bucket. The dependency caches Aa in slot
  // one, which belongs to BB in the entry module after alias rebinding.
  const files = {
    "dep.watt": `(module
      (func $other)
      (func $Aa (result i32) i32.const 5)
      (func (export "value") (result i32) call $Aa))`,
    "main.watt": `(module
      (import-source "dep.watt" "value" (func $value (result i32)))
      (func $BB (result i32) i32.const 2)
      (func $Aa (result i32) i32.const 3)
      (global $Aa i32 (i32.const 4))
      (global $BB i32 (i32.const 1))
      (func (export "probe") (result i32)
        (block $same (block $same (br $same)) (return
          (i32.add (call $value) (i32.add (call $Aa) (i32.add (call $BB)
            (i32.add (global.get $BB) (global.get $Aa)))))))
        i32.const 0))`,
  };
  const build = () => compile(modules.compiler, files, "main.watt");
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(build())).exports.probe(), 15);
  files["main.watt"] = "(module (func $Aa) (func $Aa))";
  assert.throws(build, /invalid or unsupported/);
  files["main.watt"] = "(module (global $Aa i32 (i32.const 1)) (global $Aa i32 (i32.const 2)))";
  assert.throws(build, /invalid or unsupported/);
});

test("each inline case starts with a fresh mutable global", async () => {
  const user = "fresh-tests";
  const path = "state.watt";
  const source = `(module
    (global $total (mut i32) (i32.const 0))
    (func $add (export "add") (param $x i32) (result i32)
      (test (args 1) (expect 1))
      (test (args 2) (expect 2))
      (global.set $total (i32.add (global.get $total) (local.get $x)))
      (global.get $total)))`;
  assert.equal(
    (await post({ action: "write_source", source, path, revision: 0 }, user))
      .revision,
    1,
  );
  const result = (await tool("test", { path }, user)).structuredContent;
  assert.equal(result.output.match(/PASS /g).length, 2);
});

import { agentArgs } from "./site/worker/terminal.mjs";
import { author } from "./site/worker/agent.mjs";

test("install the exact public CLI catalog atomically, including compiler sources", async () => {
  const organizations = JSON.parse(read(dir + "/public/library.json", "utf8"));
  assert.equal(
    organizations.find((org) => org.id === "watt").owner,
    "Sendanor",
  );
  const entries = sources(organizations);
  const tree = group(entries, "watt/examples/link/");
  assert.deepEqual(folders(tree), [
    "watt/examples",
    "watt/examples/link",
    "watt/examples/link/lib",
    "watt/examples/link/src",
  ]);
  assert.equal(tree.length, 2);
  assert.equal(group(entries, "watt/").length, 0);
  assert.equal(group(entries, "watt/examples/lin").length, 0);
  assert.equal(group(entries, "watt/examples/link/src/main.watt").length, 1);
  assert.equal(search(tree, "IMPORT-SOURCE").length, 1);
  assert.equal(search(tree, "link").length, 2);
  const fork = sources([
    ...organizations,
    { ...organizations[0], id: "other" },
  ]);
  assert.equal(group(fork, "other/examples/link").length, 2);
  assert.equal(group(fork, "watt/examples/link").length, 2);
  assert.equal(
    (await post({ action: "install", revision: 0, entries: tree }, "nested"))
      .revision,
    1,
  );
  assert.equal(
    (
      await post(
        { action: "run", path: "watt/examples/link/src/main.watt" },
        "nested",
      )
    ).output,
    "8",
  );
  for (const [path, source] of entries) {
    assert.match(path, /^watt\/(bootstrap|examples)\//);
    assert.equal(source, read(path.slice(5), "utf8"));
    assert.match(source, /@license MIT/);
  }
  const user = "library";
  assert(
    (
      await post(
        {
          action: "install",
          revision: 0,
          entries: [
            ["new.watt", "x"],
            ["main.watt", "duplicate"],
          ],
        },
        user,
      )
    ).error,
  );
  assert.equal((await post({ action: "workspace" }, user)).revision, 0);
  assert.equal(
    (await post({ action: "install", revision: 0, entries }, user)).revision,
    1,
  );
  const ws = await post({ action: "workspace" }, user);
  assert(ws.files["watt/bootstrap/compiler.watt"].length > 150000);
  assert.equal(Object.keys(ws.files).length, entries.length + 2);
  assert((await post({ action: "install", revision: 1, entries }, user)).error);
  assert(
    (
      await post(
        { action: "check", path: "watt/examples/square/square.watt" },
        user,
      )
    ).passed,
  );
  assert.equal(
    (
      await post(
        { action: "run", path: "watt/examples/link/src/main.watt" },
        user,
      )
    ).output,
    "8",
  );
  assert.equal(
    (await post({ action: "repl", expr: "i32.const 77" }, user)).output,
    "77",
  );
  assert((await post({ action: "repl", expr: "x".repeat(4097) }, user)).error);
});

test("WASI commands get only argv and stdin and report both streams and status", async () => {
  const owner = "isolated-wasi";
  const cmd = (raw, extra = {}) => post({ action: "shell", raw, revision: 1, ...extra }, owner);
  const sources = {
    probe: read("tests/wasi-command.wat", "utf8"),
    hello: read("examples/hello-wasi.wat", "utf8"),
    loop: "(module (memory (export \"memory\") 1) (func (export \"_start\") (loop $again (br $again))))",
    loader: '(module (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32))) (memory (export "memory") 1) (func (export "_start") (drop (call $launch (i32.const 0) (i32.const 0) (i32.const 0)))))',
  };
  const artifacts = {};
  for (const [name, source] of Object.entries(sources)) {
    artifacts["bin/" + name + ".wasm"] = encode(compile(modules.compiler, { "main.watt": source }, "main.watt"));
  }
  await commit(env.DB, owner, { revision: 0, directories: ["bin"], files: { "private.watt": "data" }, artifacts });
  const saved = await snapshot(env.DB, owner);
  const probe = await cmd("run --wasi probe.wasm -- 'two arg' --help", { cwd: "bin", stdin: "stream" });
  assert.equal(probe.stdout, "two argstream", probe.error);
  assert.equal(probe.stderr, "--help");
  assert.equal(probe.status, 7);
  assert.equal(probe.passed, false);
  assert.match(probe.output, /Exit status 7/);
  const hello = await cmd("run bin/hello.wasm --wasi");
  assert.equal(hello.status, 0);
  assert.equal(hello.passed, true);
  assert.equal(hello.output, "Hello world!\n");
  for (const raw of ["run --wasi bin/loader.wasm", "run --wasi bin/loop.wasm", "run --wasi bin/probe.wasm",
    "run --wasi private.watt", "run --wasi /tmp/bad.wasm", "run --wasi bin/hello.wasm --invoke main"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  assert.ok((await cmd("run --wasi bin/hello.wasm", { stdin: "x".repeat(65537) })).error);
  assert.deepEqual(await snapshot(env.DB, owner), saved);
  assert.ok((await post({ action: "shell", raw: "run --wasi bin/hello.wasm", revision: 0 }, "other-wasi")).error);
});

const scalarCalls = `(module
  (func (export "main") (result i32) (test (args) (expect 12)) i32.const 12)
  (func (export "twice 8") (result i32) i32.const 42)
  (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add)
  (func (export "twice") (param i32) (result i32) local.get 0 i32.const 2 i32.mul))`;

test("scalar calls preserve quoted names and argument boundaries", async () => {
  const owner = "scalar-arguments";
  const files = { "math.watt": scalarCalls };
  const artifacts = { "math.wasm": encode(compile(modules.compiler, files, "math.watt")) };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
  const before = await snapshot(env.DB, owner);
  const cmd = raw => post({ action: "shell", raw, revision: before.revision }, owner);
  for (const input of ["math.watt", "math.wasm"]) {
    assert.equal((await cmd('run --invoke "twice 8" ' + input)).output, "42");
    assert.equal((await cmd("run " + input + " twice 8")).output, "16");
    assert.equal((await cmd("run " + input + " sum 7 8")).output, "15");
    for (const words of ['--invoke ""', 'twice "" 8', '"twice  8"', 'sum "7 8"', '--invoke "twice 9"']) {
      const result = await cmd("run " + input + " " + words);
      assert.equal(result.passed, false, words);
      assert.match(result.output, /^Error:/, words);
    }
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

for (const root of ["image", "tree", "/home"]) {
  test("binary execution and replay only read " + root, async () => {
    const owner = "disk-binary-" + root;
    const bad = '(module (func (export "main") (result i32) i32.const 1))';
    await commit(env.DB, owner, { revision: 0, directories: [], files: { "math.watt": scalarCalls },
      artifacts: { "bad.wasm": encode(compile(modules.compiler, { "bad.watt": bad }, "bad.watt")) } });
    let revision = 1;
    const cmd = raw => post({ action: "shell", raw, revision }, owner);
    for (const raw of ["test math.watt math.wasm suite.wasm", "disk create image math.wasm suite.wasm bad.wasm",
      "disk create --dir tree math.wasm suite.wasm bad.wasm"]) {
      const saved = await cmd(raw);
      assert.equal(saved.revision, ++revision, saved.error || raw);
    }
    if (root === "/home") {
      for (const input of ["math.watt", "math.wasm"]) {
        assert.equal((await cmd("run --invoke twice " + input + " -4")).output, "-8");
        assert.ok((await cmd("run " + input + " --invoke twice --invoke main")).error);
      }
    }
    const before = await snapshot(env.DB, owner);
    assert.equal((await cmd("run --disk " + root + " math.wasm")).output.trim(), "12");
    assert.equal((await cmd("run --invoke twice --disk " + root + " /home/math.wasm -3")).output.trim(), "-6");
    assert.equal((await cmd("run math.wasm twice 8 --disk " + root)).output.trim(), "16");
    assert.equal((await cmd('run math.wasm --invoke "twice 8" --disk ' + root)).output, "42");
    assert.equal((await cmd('run --disk ' + root + ' math.wasm sum "7 8"')).passed, false);
    const replay = "test --disk " + root + " suite.wasm ";
    assert.equal((await cmd(replay + "--target math.wasm")).passed, true);
    const failed = await cmd(replay + "--impl bad.wasm");
    assert.equal(failed.passed, false);
    assert.match(failed.output, /FAIL/);
    for (const raw of ["run --disk tree ../math.wasm", "run --disk image missing.wasm",
      "run --disk image --disk tree math.wasm", "test --disk tree suite.wasm --target math.wasm --coverage",
      "test --disk tree suite.wasm --target math.wasm --report out.json"]) {
      assert.ok((await cmd(raw)).error, raw);
    }
    assert.deepEqual(await snapshot(env.DB, owner), before);
    assert.equal((await cmd("disk put math.wasm bad.wasm")).revision, ++revision);
    assert.equal((await cmd("run --disk /home math.wasm")).output.trim(), "1");
    if (root !== "/home") {
      const raw = "test --disk " + root + " suite.wasm --target math.wasm";
      const result = await cmd(raw);
      assert.equal(result.passed, true, result.error || result.output);
      assert.ok((await post({ action: "shell", raw, revision: 0 }, "other-binary")).error);
    }
  });
}

test("external Markdown and tasks retain order, escaping and source locations", async () => {
  const owner = "external-text";
  const files = {
    "main.watt": "(module $m\n;; @todo Local\n;; @since 1\n(func $f))",
    "docs.watt": "(module $m\n;; @todo Other\n;; @since 1\n;; @example A < B & C\n(func $f))",
  };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const cmd = raw => post({ action: "shell", raw, revision: 1 }, owner);
  const warning = "docs.watt:2:10 DOC_CONFLICT Conflicting f/doc/todo/0\n  also at main.watt:2:10\n";
  const markdown = "## `f`\n\n**todo** Local\n\n**since** 1\n\n**example** A &lt; B &amp; C\n\n";
  const tasks = "main.watt:2:4 TODO Local\ndocs.watt:2:4 TODO Other\n";
  assert.equal((await cmd("doc main.watt --external docs.watt")).output, markdown + warning);
  assert.equal((await cmd("doc --external docs.watt main.watt --format markdown")).output, markdown + warning);
  assert.equal((await cmd("lint main.watt --external docs.watt")).output, warning);
  for (const op of ["doc", "lint"]) {
    const raw = op + " --format tasks --external docs.watt main.watt";
    assert.equal((await cmd(raw)).output, tasks + warning);
    assert.match((await cmd(raw + " --strict")).error, /DOC_CONFLICT/);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("external JSON preserves conflicting alias locations and never writes", async () => {
  const owner = "external-json";
  const fixture = JSON.parse(read("tests/external-docs.json", "utf8"));
  const files = { "src/main.watt": fixture["main.watt"], "src/docs.watt": fixture["docs.watt"] };
  await commit(env.DB, owner, { revision: 0, directories: ["src"], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const cmd = raw => post({ action: "shell", raw, revision: 1, cwd: "src" }, owner);
  for (const op of ["doc", "lint"]) {
    const result = await cmd(op + " --external docs.watt main.watt --format json");
    assert.equal(result.passed, true, result.error);
    const report = JSON.parse(result.output);
    const [field] = report.symbols[0].fields;
    assert.equal(field.id, "f/doc/since");
    assert.equal(field.file, "src/docs.watt");
    assert.equal(field.value, "First");
    assert.deepEqual(report.diagnostics, [{ code: "DOC_CONFLICT", message: "Conflicting f/doc/since",
      span: fixture.conflict, file: "src/docs.watt", related: ["src/docs.watt", fixture.related[1]] }]);
    const strict = await cmd(op + " main.watt --json --external docs.watt --strict");
    assert.equal(strict.passed, false, strict.error);
    assert.deepEqual(JSON.parse(strict.output), report);
  }
  for (const raw of ["doc main.watt --external missing.watt --json",
    "doc main.watt --json --external docs.watt --external docs.watt",
    "lint main.watt --style --external docs.watt", "doc main.watt --external"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("external signatures compare the full type name and retain the original spelling", async () => {
  const owner = "external-named-type";
  const type = '$"unit\\00A"';
  const stub = name =>
    "(module $m\n;; @since 1\n(func $id (param $v " + name + ") (result " + name + ")))";
  const files = {
    "cost.watt": "(module $m (distinct " + type + " i32) (distinct $\"unit\\00B\" i32)" +
      " (func $id (param $v " + type + ") (result " + type + ") local.get $v))",
    "same.watt": stub('$"unit\\00\\41"'),
    "different.watt": stub('$"unit\\00B"'),
  };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const bind = file => post({
    action: "shell", raw: "doc cost.watt --external " + file + " --json --strict", revision: 1,
  }, owner);
  const result = await bind("same.watt");
  assert.equal(result.passed, true, result.error);
  const symbol = JSON.parse(result.output).symbols.find(s => s.name === "id");
  assert.deepEqual(symbol.params, [["v", type]]);
  assert.deepEqual(symbol.results, [type]);
  assert.ok(symbol.fields.some(f => f.file === "same.watt" && f.value === "1"));
  const mismatch = await bind("different.watt");
  assert.ok(mismatch.error, JSON.stringify(mismatch));
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("WATT resolves external declarations by symbol and export before rendering", () => {
  const fixture = JSON.parse(read("tests/external-docs.json", "utf8"));
  const bind = (entry, stub) => JSON.parse(executeWasi(modules.source,
    ["source.wasm", "doc-bind", "main.watt", "docs.watt"],
    { "main.watt": entry, "docs.watt": stub }, "", null, { outputs: [] }).output);
  assert.deepEqual(bind(fixture["main.watt"], fixture["docs.watt"]), ["f", "f"]);
  const entry = '(module $m (func $f (param $x i32) (result i32) local.get 0) (export "alias" (func 0x0)))';
  const stub = "(module $m (func $alias (param $x i32) (result i32)))";
  assert.deepEqual(bind(entry, stub), ["f"]);
  assert.deepEqual(bind(entry, "(module $m)"), []);
  for (const bad of [stub.replace("$m", "$z"), stub.replace("$x", "$y"),
    stub.replace("result i32", "result f32"), stub.replace("$alias", "$unknown")]) {
    assert.throws(() => bind(entry, bad));
  }
  assert.throws(() => bind(entry.replace("(export", "(func $alias) (export"), stub));
});

test("document, lint and format with an explicit source root", async () => {
  const owner = "source-tool-root";
  const lib = '(module (func (export "value") (result i32) i32.const 42))';
  const app = '(module\n(import-source "lib.watt" "value" (func $v (result i32)))\n(func (export "main") (result i32) call $v))\n';
  const files = { "src/lib.watt": lib, "src/main.watt": app, "src2/lib.watt": lib,
    "src/escape.watt": app.replace("lib.watt", "../src2/lib.watt") };
  await commit(env.DB, owner, { revision: 0, directories: ["src", "src2"], files, artifacts: {} });
  let revision = 1;
  const cmd = raw => post({ action: "shell", raw, revision, cwd: "src", current: "src/main.watt" }, owner);
  const before = await snapshot(env.DB, owner);
  for (const op of ["doc --json", "lint --format json", "lint --style"]) {
    const expected = await cmd(op + " main.watt");
    assert.equal(expected.passed, true, expected.error);
    assert.equal((await cmd(op + " --root . main.watt")).output, expected.output);
  }
  for (const raw of ["doc escape.watt --root .", "lint --root . escape.watt",
    "fmt escape.watt --write --root .", "fmt --root . --root . main.watt",
    "fmt --root . main.watt --check", "doc main.watt --root", "lint --root --style main.watt"]) {
    const result = await cmd(raw);
    assert.ok(result.error || result.passed === false, raw);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const preview = await cmd("fmt --root . main.watt");
  assert.notEqual(preview.output, app);
  const saved = await cmd("fmt --write main.watt --root .");
  assert.equal(saved.revision, ++revision, saved.error);
  assert.equal((await snapshot(env.DB, owner)).files["src/main.watt"], preview.output);
  assert.equal((await cmd("fmt --root . main.watt --check")).passed, true);
});

test("source roots filter imports before check, build and run", async () => {
  const owner = "source-grant";
  const lib = '(module (func (export "value") (result i32) i32.const 42))';
  const app = '(module (import-source "lib.watt" "value" (func $v (result i32))) (func (export "main") (result i32) call $v))';
  const files = { "src/lib.watt": lib, "src/main.watt": app, "src2/lib.watt": lib,
    "src/escape.watt": app.replace("lib.watt", "../src2/lib.watt") };
  const artifacts = { "local.wasm": encode(read(dir + "/worker/compiler.wasm")) };
  await commit(env.DB, owner, { revision: 0, directories: ["src", "src2"], files, artifacts });
  let revision = 1;
  const cmd = (raw, cwd = "") => post({ action: "shell", raw, revision, cwd }, owner);
  const check = await cmd("check --root src src/main.watt");
  assert.equal(check.passed, true, check.error);
  const built = await cmd("build src/main.watt -o app.wasm --root src");
  assert.equal(built.revision, ++revision, built.error);
  assert.equal((await cmd("run app.wasm")).output, "42");
  assert.equal((await cmd("run --root . main.watt", "src")).output, "42");
  assert.equal((await cmd("run src/escape.watt --root /home")).output, "42");
  assert.equal((await cmd("watt --compiler local.wasm run src/main.watt --root src")).output, "42");
  const before = await snapshot(env.DB, owner);
  const good = await cmd("query --root src src/main.watt");
  assert.deepEqual(JSON.parse(good.output).diagnostics, []);
  const outside = await cmd("query --root src src/escape.watt");
  assert.equal(JSON.parse(outside.output).diagnostics[0].code, "INVALID_SOURCE");
  for (const raw of ["query --root src src2/lib.watt", "query --root missing src/main.watt",
    "watt --compiler local.wasm check --root src src/escape.watt",
    "build --root src src/escape.watt -o app.wasm", "run --root src src2/lib.watt",
    "check --root missing src/main.watt", "build --root src --root src src/main.watt",
    "check src/main.watt --root", "check --root src", "check --root src a.wasm b.wasm",
    "run --root src --disk /home app.wasm"]) {
    const result = await cmd(raw);
    assert.ok(result.error || result.passed === false, raw);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("WASI root loads an outer command and grants only the chosen folder", async () => {
  const owner = "wasi-root";
  const code = read("tests/wasi-disk.wat", "utf8");
  const build = text => encode(compile(modules.compiler, { "main.watt": text }, "main.watt"));
  await commit(env.DB, owner, {
    revision: 0, directories: ["project"],
    files: { "input.watt": "outer\n", "project/input.watt": "inside\n" },
    artifacts: {
      "copy.wasm": build(code),
      "fail.wasm": build(code.replace("(call $exit (i32.const 0))", "(call $exit (i32.const 7))")),
      "trap.wasm": build(code.replace("(call $exit (i32.const 0))", "unreachable")),
    },
  });
  let revision = 1;
  const cmd = (raw, cwd = "") => post({ action: "shell", raw, revision, cwd }, owner);
  const outer = await cmd("run --wasi --root . copy.wasm");
  assert.equal(outer.stdout, "outer\n", outer.error);
  assert.equal(outer.revision, ++revision);
  const workspace = await snapshot(env.DB, owner);
  workspace.files["private.watt"] = "outside";
  await commit(env.DB, owner, workspace);
  revision++;
  const before = await snapshot(env.DB, owner);
  assert.equal((await cmd("run --wasi --root project fail.wasm")).status, 7);
  for (const raw of ["run --wasi --root project trap.wasm", "run --root ../project --wasi copy.wasm",
    "run --wasi --root project --disk /home copy.wasm", "run --wasi --root input.watt copy.wasm",
    "run --wasi --root project --root . copy.wasm", "run --wasi --root /tmp copy.wasm"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const result = await cmd("run --root project --wasi copy.wasm");
  assert.equal(result.stdout, "inside\n", result.error);
  assert.equal(result.revision, ++revision);
  const again = await cmd("run /home/copy.wasm --root . --wasi", "project");
  assert.equal(again.stdout, "inside\n", again.error);
  assert.equal(again.revision, revision);
  const saved = await snapshot(env.DB, owner);
  assert.equal(saved.files["project/result.watt"], "inside\n");
  assert.equal(saved.files["result.watt"], "outer\n");
});

test("WASI disk grants isolate module lookup and commit only successful changes", async () => {
  const code = read("tests/wasi-disk.wat", "utf8");
  const compileCommand = text => encode(compile(modules.compiler, { "main.watt": text }, "main.watt"));
  const artifacts = {
    "copy.wasm": compileCommand(code),
    "fail.wasm": compileCommand(code.replace("(call $exit (i32.const 0))", "(call $exit (i32.const 7))")),
    "trap.wasm": compileCommand(code.replace("(call $exit (i32.const 0))", "unreachable")),
    "data.wasm": compileCommand(code.replace("result.watt", "result.data")),
  };
  for (const selector of ["image", "tree", "/home"]) {
    const owner = "wasi-" + selector;
    await commit(env.DB, owner, { revision: 0, directories: [], files: { "input.watt": "selected\n" }, artifacts });
    let revision = 1;
    const cmd = raw => post({ action: "shell", raw, revision }, owner);
    if (selector !== "/home") {
      const flags = selector === "tree" ? "--dir " : "";
      const result = await cmd("disk create " + flags + selector + " input.watt copy.wasm fail.wasm trap.wasm data.wasm");
      assert.equal(result.revision, ++revision, result.error);
      const workspace = await snapshot(env.DB, owner);
      workspace.files["private.watt"] = "outside";
      workspace.files["input.watt"] = "outer";
      workspace.artifacts["copy.wasm"] = artifacts["trap.wasm"];
      await commit(env.DB, owner, workspace);
      revision++;
    }
    const before = await snapshot(env.DB, owner);
    const run = name => cmd("run --wasi --disk " + selector + " " + name);
    const failed = await run("fail.wasm");
    assert.equal(failed.status, 7, failed.error);
    assert.ok((await run("trap.wasm")).error);
    assert.ok((await run("../copy.wasm")).error);
    assert.ok((await run("missing.wasm")).error);
    assert.deepEqual(await snapshot(env.DB, owner), before);
    const result = await run("copy.wasm");
    assert.equal(result.stdout, "selected\n", result.error);
    assert.equal(result.revision, ++revision);
    assert.equal((await cmd("disk cat " + selector + " result.watt")).output, "selected\n");
    assert.equal((await cmd("run copy.wasm --disk " + selector + " --wasi")).revision, revision);
    const data = await run("data.wasm");
    assert.equal(data.revision, ++revision, data.error);
    assert.equal((await cmd("disk cat " + selector + " result.data")).output, "selected\n");
    if (selector !== "/home") {
      const saved = await snapshot(env.DB, owner);
      assert.equal(saved.files["input.watt"], "outer");
      assert.equal(saved.files["result.watt"], undefined);
    }
    assert.ok((await cmd("run --wasi --disk /tmp copy.wasm")).error);
    const scalar = await cmd("run --disk " + selector + " copy.wasm");
    assert.ok(scalar.error || scalar.passed === false);
  }
});

test("WATT creates canonical disk images from saved private files", async () => {
  const cases = JSON.parse(read("tests/disk-create.json", "utf8"));
  const owner = "image-writer";
  const disk = { revision: 0, directories: ["lib", "z", "bin", "other"], files: {}, artifacts: {} };
  for (const [path, bytes] of Object.entries(cases.files)) {
    if (path.endsWith(".wasm")) disk.artifacts[path] = Buffer.from(bytes).toString("base64");
    else disk.files[path] = Buffer.from(bytes).toString();
  }
  await commit(env.DB, owner, disk);
  let revision = 1;
  const cmd = (raw, extra = {}) => post({ action: "shell", raw, revision, ...extra }, owner);
  for (const { sources, hex } of cases.images) {
    const path = "demo" + revision + ".wdisk";
    const raw = ["disk", "create", path, ...sources].join(" ");
    const response = await cmd(raw);
    assert.equal(response.revision, ++revision, JSON.stringify(response));
    assert.equal(Buffer.from(response.download.wasm, "base64").toString("hex"), hex);
    assert.equal((await snapshot(env.DB, owner)).artifacts[path], response.download.wasm);
    const paths = sources.map(name => "/home/" + name.split("/").pop()).sort();
    assert.deepEqual(JSON.parse((await cmd("disk list " + path + " --json")).output), paths);
    const report = JSON.parse((await cmd("disk snapshot " + path)).output);
    assert.equal(report.revision, createHash("sha256").update(Buffer.from(hex, "hex").subarray(-32)).digest("hex"));
    assert.deepEqual(report.files, sources.length ? [["a.watt", "(module)\n"], ["empty.watt", ""]] : []);
    if (paths.length) assert.equal((await cmd("disk cat " + path + " /home/a.watt")).output, "(module)\n");
    assert.ok((await cmd("disk cat " + path + " ../lib/a.watt")).error);
    assert.ok((await cmd(raw)).error);
  }
  const saved = await snapshot(env.DB, owner);
  for (const args of cases.rejected) {
    assert.ok((await cmd("disk create failed.wdisk " + args.join(" "))).error);
  }
  for (const path of ["lib", "lib/a.watt", "bad.wasm", "/tmp/file", "../escape", "--dir"]) {
    assert.ok((await cmd("disk create " + path)).error);
  }
  assert.ok((await cmd("disk create new.wdisk", { dirty: true })).error);
  assert.ok((await cmd("disk create new.wdisk", { revision: 1 })).error);
  assert.deepEqual(await snapshot(env.DB, owner), saved);
  assert.ok((await post({ action: "shell", raw: "disk create stolen.wdisk lib/a.watt", revision: 0 }, "other-writer")).error);
});

test("named reads reject invalid images and confine the inner path", async () => {
  const owner = "image-reader";
  const image = (path, dir = "lib") => {
    const body = Buffer.concat([
      Buffer.from("WATTDISK\x01"), Buffer.from([1,0,0,0,path.length,0,1,0,0,0]),
      Buffer.from(path), Buffer.from("xDIRS"), Buffer.from([1,0,0,0,dir.length,0]), Buffer.from(dir),
    ]);
    return Buffer.concat([body, createHash("sha256").update(body).digest()]);
  };
  const broken = image("lib/a.watt");
  broken[19] ^= 1;
  await commit(env.DB, owner, {
    revision: 0, directories: ["nested"], files: { "outside.watt": "private" },
    artifacts: {
      "nested/valid": encode(image("lib/a.watt")), "broken": encode(broken),
      "invalid": encode(image("../file")), "conflict": encode(image("lib")),
    },
  });
  const cmd = raw => post({ action: "shell", raw, revision: 1, cwd: "nested" }, owner);
  assert.equal((await cmd("disk cat valid lib/a.watt")).output, "x");
  assert.equal((await cmd("disk cat /home outside.watt")).output, "private");
  for (const raw of ["disk list ../broken", "disk snapshot ../invalid", "disk list ../conflict",
    "disk cat valid /home/../outside.watt", "disk cat valid outside.watt", "disk list ../nested",
    "disk list valid --json --json", "disk snapshot valid --json", "disk list valid --bad"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  assert.ok((await cmd("disk put valid lib ../outside.watt")).error);
  assert.ok((await cmd("disk put valid lib/a.watt/child ../outside.watt")).error);
  const updated = await cmd("disk put valid lib/new.watt ../outside.watt");
  assert.equal(updated.revision, 2, updated.error);
  const bytes = Buffer.from(updated.download.wasm, "base64");
  assert.deepEqual(bytes.subarray(-45, -32), image("lib/a.watt").subarray(-45, -32));
  assert.deepEqual(bytes.subarray(-32), createHash("sha256").update(bytes.subarray(0, -32)).digest());
});

test("directory disks publish the exact marker and contents in one owner revision", async () => {
  const cases = JSON.parse(read("tests/disk-create.json", "utf8"));
  for (const local of [false, true]) {
    const owner = "disk-tree-" + local;
    const disk = { revision: 0, directories: ["lib", "z", "bin", "other"], files: {}, artifacts: {} };
    for (const [path, bytes] of Object.entries(cases.files)) {
      if (path.endsWith(".wasm")) disk.artifacts[path] = Buffer.from(bytes).toString("base64");
      else disk.files[path] = Buffer.from(bytes).toString();
    }
    await commit(env.DB, owner, disk);
    let revision = 1;
    if (local) {
      const entries = ["compiler", "shell", "source", "tools", "library"].map(name => {
        const path = "bootstrap/" + name + ".watt";
        return [path, read(path, "utf8")];
      });
      assert.equal((await post({ action: "install", entries, revision }, owner)).revision, ++revision);
      const active = await post({ action: "set_toolset", folder: "bootstrap", revision }, owner);
      assert.equal(active.revision, ++revision, active.error);
    }
    const cmd = raw => post({ action: "shell", raw, revision }, owner);
    for (const { sources } of cases.images) {
      const root = "tree" + revision;
      const raw = ["disk", "create", "--dir", root, ...sources].join(" ");
      const result = await cmd(raw);
      assert.equal(result.revision, ++revision, result.error);
      const saved = await snapshot(env.DB, owner);
      assert(saved.directories.includes(root + "/files"));
      const list = sources.map(name => "/home/" + name.split("/").pop() + "\n").sort().join("");
      assert.equal((await cmd("disk list " + root)).output, list);
      const report = JSON.parse((await cmd("disk snapshot " + root)).output);
      assert.deepEqual(report.files, sources.length ? [["a.watt", "(module)\n"], ["empty.watt", ""]] : []);
      if (sources.length) assert.equal((await cmd("disk cat " + root + " a.watt")).output, "(module)\n");
      assert.ok((await cmd("disk cat " + root + " lib/a.watt")).error);
      assert.equal((await cmd("cat " + root + "/.watt-disk")).output, "WATT files 1\n");
      for (const path of sources) {
        const dest = root + "/files/" + path.split("/").pop();
        const bytes = path.endsWith(".wasm") ? Buffer.from(saved.artifacts[dest], "base64") : Buffer.from(saved.files[dest]);
        assert.deepEqual([...bytes], cases.files[path]);
      }
      assert.ok((await cmd(raw)).error);
    }
    const saved = await snapshot(env.DB, owner);
    for (const sources of cases.rejected) {
      assert.ok((await cmd("disk create --dir failed " + sources.join(" "))).error);
    }
    assert.ok((await cmd("disk create --dir --dir x")).error);
    assert.deepEqual(await snapshot(env.DB, owner), saved);
  }
});

test("named disk writes recheck revisions and preserve the original source", async () => {
  for (const tree of [false, true]) {
    const owner = "named-put-" + tree;
    const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
    const raw = "disk put saved /home/input/demo.watt main.watt";
    const original = await snapshot(env.DB, owner);
    assert.equal((await cmd("disk create " + (tree ? "--dir " : "") + "saved", 0)).revision, 1);
    const initial = await snapshot(env.DB, owner);
    const pin = JSON.parse((await cmd("disk snapshot saved", 1)).output).revision;
    const preview = await cmd(raw + " --dry-run --revision " + pin, 1);
    assert.match(preview.output, /^Create \/home\/input\/demo.watt/);
    assert.ok(preview.output.includes(pin));
    assert.deepEqual(await snapshot(env.DB, owner), initial);
    const created = await cmd(raw + " --revision " + pin, 1);
    assert.equal(created.revision, 2, created.error);
    assert.equal((await cmd("disk cat saved input/demo.watt", 2)).output, original.files["main.watt"]);
    const after = await snapshot(env.DB, owner);
    assert.match((await cmd(raw + " --revision " + pin, 2)).error, /Stale/);
    assert.match((await cmd(raw + " --dry-run", 2)).output, /^Unchanged /);
    assert.equal((await cmd(raw, 2)).revision, 2);
    for (const target of ["../escape", "input", "input/demo.watt/child.watt", "/tmp/bad.watt"]) {
      assert.ok((await cmd("disk put saved " + target + " main.watt", 2)).error, target);
    }
    const replace = "disk put saved input/demo.watt add.watt";
    assert.match((await cmd(replace + " --dry-run", 2)).output, /^Replace /);
    assert.deepEqual(await snapshot(env.DB, owner), after);
    assert.equal((await cmd(replace, 2)).revision, 3);
    assert.equal((await cmd("disk cat saved input/demo.watt", 3)).output, original.files["add.watt"]);
    assert.equal((await cmd("disk put saved main.watt main.watt", 3)).revision, 4);
    assert.equal((await cmd("disk cat saved main.watt", 4)).output, original.files["main.watt"]);
    assert.equal((await snapshot(env.DB, owner)).files["main.watt"], original.files["main.watt"]);
  }
});

test("WATT disk put previews, pins and publishes only the requested bytes", async () => {
  const owner = "disk-put";
  const cmd = (raw, revision = 0, extra = {}) => post({ action: "shell", raw, revision, ...extra }, owner);
  const initial = await snapshot(env.DB, owner);
  const pin = JSON.parse((await cmd("disk snapshot")).output).revision;
  const bytes = Buffer.byteLength(initial.files["main.watt"]);
  const copy = "disk put /home new.watt main.watt";
  const preview = await cmd(copy + " --dry-run --revision " + pin);
  assert.equal(preview.output, "Create /home/new.watt  0 -> " + bytes + " bytes\nNo changes saved. Recheck with --revision " + pin + "\n");
  assert.deepEqual(await snapshot(env.DB, owner), initial);
  for (const raw of [copy+" --dry-run --dry-run", copy+" --revision "+pin+" --revision "+pin,
    "disk put x.watt missing.watt", "disk put x.watt /tmp/file", "disk put x.wasm main.watt"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  assert.ok((await cmd(copy, 0, {dirty:true})).error);
  assert.equal((await cmd(copy+" --revision "+pin)).revision, 1);
  assert.equal((await cmd("disk cat new.watt", 1)).output, initial.files["main.watt"]);
  assert.match((await cmd(copy+" --revision "+pin, 1)).error, /Stale/);
  assert.match((await cmd(copy+" --dry-run", 1)).output, /^Unchanged /);
  assert.equal((await cmd("disk put new.watt new.watt", 1)).revision, 1);
  assert.match((await cmd("disk put new.watt add.watt --dry-run", 1)).output, /^Replace /);
  assert.equal((await cmd("disk put new.watt add.watt", 1)).revision, 2);
  assert.equal((await cmd("disk cat new.watt", 2)).output, initial.files["add.watt"]);
  assert.equal((await cmd("build main.watt first.wasm", 2)).revision, 3);
  assert.ok((await cmd("disk put second.watt first.wasm", 3)).error);
  assert.equal((await cmd("disk put second.wasm first.wasm", 3)).revision, 4);
  const disk = await snapshot(env.DB, owner);
  assert.equal(disk.artifacts["first.wasm"], disk.artifacts["second.wasm"]);
  assert.equal((await cmd("disk put second.wasm first.wasm --dry-run", 4)).revision, 4);
  assert.deepEqual(await snapshot(env.DB, owner), disk);
});

test("WATT disk reads use the entire current mount and respect owner boundaries", async () => {
  const owner = "disk-reader";
  const source = "(module)\n";
  await post({ action: "install", entries: [["sub/demo.watt", source]], revision: 0 }, owner);
  const cmd = raw => post({ action: "shell", raw, revision: 1, cwd: "sub" }, owner);
  const saved = JSON.parse((await cmd("disk snapshot")).output);
  assert.match(saved.revision, /^[a-f0-9]{64}$/);
  assert.deepEqual(saved.files, Object.entries((await snapshot(env.DB, owner)).files).sort());
  assert.deepEqual(JSON.parse((await cmd("disk snapshot /home")).output), saved);
  assert.ok((await cmd("disk snapshot /tmp")).error);
  const isolated = await post({ action: "shell", raw: "disk snapshot", revision: 0 }, "other-reader");
  assert.ok(!isolated.output.includes("sub/demo.watt"));
  assert.notEqual(JSON.parse(isolated.output).revision, saved.revision);
  const list = await cmd("disk list /home --json");
  assert.equal(list.intent, undefined);
  const paths = JSON.parse(list.output);
  assert.ok(paths.includes("/home/sub/demo.watt") && paths.includes("/home/main.watt"));
  assert.equal((await cmd("disk list")).output, paths.join("\n") + "\n");
  assert.equal((await cmd("ls")).output, "demo.watt\n");
  assert.equal((await cmd("watt disk cat demo.watt")).output, source);
  assert.equal((await cmd("disk cat /home/sub/demo.watt")).output, source);
  for (const raw of ["disk cat", "disk cat /tmp/file", "disk list --json --json", "disk list /tmp"]) {
    assert.ok((await cmd(raw)).error, raw);
  }
  const other = await post({ action: "shell", raw: "disk list --json", revision: 0 }, "other-reader");
  assert.ok(!JSON.parse(other.output).includes("/home/sub/demo.watt"));
  assert.equal((await snapshot(env.DB, owner)).revision, 1);
});

test("shell help never requests a provider, saves edits or launches a tool", async () => {
  const owner = "help";
  const cmd = (raw) =>
    post({ action: "shell", raw, revision: 0, dirty: true }, owner);
  const version = JSON.parse(
    read("Cargo.toml", "utf8").match(/^version = (".*")/m)[1],
  );
  for (const raw of ["watt --version", "-V"]) {
    assert.equal((await cmd(raw)).output, "watt " + version + "\n");
  }
  for (const topic of [
    "generate",
    "explain",
    "rm",
    "build",
    "disk cat",
    "disk list",
    "disk create",
    "profile",
  ]) {
    const help = (await cmd("watt help " + topic)).output;
    assert(help.startsWith("Usage\n  watt " + topic));
    for (const raw of [topic + " main.watt --help", "-h " + topic]) {
      const result = await cmd(raw);
      assert.equal(result.output, help);
      assert.equal(result.intent, undefined);
      assert.equal(result.save, undefined);
    }
  }
  assert.match((await cmd("disk lsit")).error, /Did you mean 'watt disk list'/);
  assert.match(
    (await cmd("genrate draft")).error,
    /Did you mean 'watt generate'/,
  );
  assert.deepEqual((await cmd("ask -- --help")).intent, [
    "ask",
    "--",
    "--help",
  ]);
  assert.equal((await post({ action: "workspace" }, owner)).revision, 0);
});

test("the WATT CLI parses host requests and quoted strings without invoking providers", async () => {
  const cmd = (raw) =>
    post({ action: "shell", raw, revision: 0 }, "cli-parser");
  const [verb, ...args] = (
    await cmd(
      'watt generate "Add two" --output sum.watt --use math.watt --suite test.watt',
    )
  ).intent;
  const resolve = (path) => "src/" + path;
  const { path, question, suite, use } = agentArgs(verb, args, resolve, "");
  assert.deepEqual(
    { path, question, suite, use },
    {
      path: "src/sum.watt",
      question: "Add two",
      suite: "src/test.watt",
      use: ["src/math.watt"],
    },
  );
  const [, ...explain] = (
    await cmd("explain main.watt --lines 2-3 --question 'why?'")
  ).intent;
  assert.deepEqual(explain, ["main.watt", "2-3", "why?", "text", ""]);
  assert.equal(agentArgs("explain", explain, resolve, "").question, "why?");
  assert.match((await cmd("explain --mcp-port 123")).error, /local shell/);
  assert.match((await cmd("explain missing.watt")).error, /not found/);
  assert((await cmd("explain --json --json")).error);
  assert((await cmd("explain a.watt b.watt")).error);
  assert.equal(
    agentArgs("optimize", (await cmd("optimize")).intent.slice(1), resolve).path,
    "src/main.watt",
  );
  assert.match((await cmd("explain 'unfinished")).error, /quoted/);
  const [, ...resume] = (await cmd("optimize --iterations=2 --session work.json --resume")).intent;
  assert.deepEqual(agentArgs("optimize", resume, resolve), {
    path: "src/main.watt", question: "", suite: undefined, use: [],
    iterations: 2, session: "src/work.json", resume: true,
  });
  assert((await cmd("generate x --output a.watt --output b.watt")).error);
  assert((await cmd("optimize --suite a.watt --suite b.watt")).error);
  assert.throws(() => agentArgs("generate", ["a.txt", "task", ""], resolve));
  const options = (await cmd("generate Make a sum --use=a.watt@123 --use b.watt --output=sum.watt")).intent;
  assert.deepEqual(options, ["generate", "sum.watt", "Make a sum", "", "1", "", "start", "a.watt@123", "b.watt"]);
  assert.deepEqual(agentArgs(options[0], options.slice(1), resolve).use, ["src/a.watt@123", "src/b.watt"]);
  assert.throws(() => agentArgs("explain", ["a.watt", "b.watt"], resolve, ""));
  assert.throws(() => agentArgs("explain", [], resolve, ""));
  assert.match((await cmd("help")).output, /explain/);
  assert.match((await cmd("watt patch x")).error, /usage/i);
  assert.match((await cmd("unknown")).error, /usage/);
  for (const raw of ["pwd\nrm main.watt", "x".repeat(3584), "ls\0other"])
    assert((await cmd(raw)).error);
  assert((await cmd("exec evil.wasm")).error);
  assert((await cmd("exec tools.wasm cp main.watt main.watt")).error);
  assert.deepEqual((await cmd("library")).intent, ["library"]);
  assert.equal((await cmd("mkdir src")).revision, 1);
});

test("index checks only selected saved sources and publishes complete reports", async () => {
  const local = (action, params = {}) => post({ action, ...params }, "index");
  const entries = [
    ["pkg/src/main.watt", read("examples/link/src/main.watt", "utf8")],
    ["pkg/lib/math.watt", read("examples/link/lib/math.watt", "utf8")],
    ["pkg/test.watt", read("examples/agent/checks.watt", "utf8")],
  ];
  assert.equal((await local("install", { revision: 0, entries })).revision, 1);
  const before = await local("workspace");
  const cmd = (raw, cwd = "pkg") =>
    local("shell", { raw, cwd, revision: 1, dirty: true });
  const sha = await digest(entries[0][1]);
  const list = (await cmd("index")).output;
  assert.equal(list.trim().split("\n").length, 3);
  assert(list.includes(" bytes  " + sha));
  const spec = "src/main.watt@" + sha;
  const text = await cmd("index " + spec + " lib/math.watt");
  assert(text.output.startsWith(spec + " ["), text.error);
  const result = await cmd(
    "watt index --root=pkg --json --benchmark test.watt " +
      "src/main.watt --claims=lib/math.watt " + spec,
    "",
  );
  assert.equal(result.passed, true, result.error);
  const report = JSON.parse(result.output);
  assert.equal(report.pins["src/main.watt"], sha);
  assert.deepEqual(
    report.entries.map(({ file, source }) => ["pkg/" + file, source]),
    entries,
  );
  assert.deepEqual(report.entries[0].rules.dependencies, ["../lib/math.watt"]);
  for (const arg of [
    "src/main.watt",
    "../main.watt",
    "missing.watt",
    "test.watt@",
    "test.watt@bad",
    "test.watt@a@b",
    "test.watt@abc test.watt@bad",
    "--root missing",
    "--json --json",
  ]) {
    const failed = await cmd("index test.watt " + arg);
    assert(failed.error && !failed.output, arg);
    if (arg.includes("@")) assert.match(failed.error, /PIN_MISMATCH/);
  }
  assert.deepEqual(await local("workspace"), before);
});

test("a private index confines each dependency to the explicitly selected paths", async () => {
  const folder = "watt/bootstrap";
  const local = (action, params) => post({ action, ...params }, "linked-index");
  const names = ["compiler", "shell", "source", "tools", "library"].map(
    (name) => name + ".watt",
  );
  const entries = names.map((name) => [
    folder + "/" + name,
    read("bootstrap/" + name, "utf8"),
  ]);
  const linked = ["src/main.watt", "lib/math.watt"];
  for (const name of linked) entries.push(["demo/" + name, read("examples/link/" + name, "utf8")]);
  entries.push(["demo/src/alias.watt", read("examples/link/src/main.watt", "utf8")
    .replace("../lib/math.watt", "../absent/../lib/math.watt")]);
  assert.equal((await local("install", { revision: 0, entries })).revision, 1);
  const active = await local("set_toolset", { revision: 1, folder });
  assert.equal(active.revision, 2, active.error);
  const index = paths => local("shell", { raw: "index --json --root demo " + paths.join(" "), revision: 2 });
  const pair = await index(linked);
  assert.equal(pair.passed, true, pair.error);
  assert.deepEqual(JSON.parse(pair.output).entries.map(entry => entry.file), linked);
  const alias = await index(["src/alias.watt", linked[1]]);
  assert.equal(alias.passed, true, alias.error);
  assert.deepEqual(JSON.parse(alias.output).entries.map(entry => entry.file), ["src/alias.watt", linked[1]]);
  const missing = await index(linked.slice(0, 1));
  assert.match(missing.error, /compiler:/);
  assert(!missing.output);
  assert.equal((await local("workspace")).revision, 2);
});

test("a private toolset indexes the entire bootstrap and installs the complete examples catalog", async () => {
  const folder = "watt/bootstrap";
  const local = (action, params) => post({ action, ...params }, "big-index");
  const names = ["compiler", "shell", "source", "tools", "library"].map(
    (name) => name + ".watt",
  );
  const entries = names.map((name) => [
    folder + "/" + name,
    read("bootstrap/" + name, "utf8"),
  ]);
  assert.equal((await local("install", { revision: 0, entries })).revision, 1);
  const active = await local("set_toolset", { revision: 1, folder });
  assert.equal(active.revision, 2, active.error);
  const result = await local("shell", {
    raw: "index --json --root " + folder + " " + names.join(" "),
    revision: 2,
  });
  assert.equal(result.passed, true, result.error);
  assert(Buffer.byteLength(result.output) > 1 << 20);
  const report = JSON.parse(result.output);
  assert.deepEqual(report.entries.map((entry) => entry.file), names);
  for (const entry of report.entries)
    assert.equal(report.pins[entry.file], await digest(entry.source));
  const before = await local("workspace");
  assert.equal(before.revision, 2);
  const exported = await local("shell", { raw: "library export", revision: 2 });
  assert.equal(exported.passed, true, exported.error);
  assert.equal(exported.output, read(dir + "/public/library.json", "utf8"));
  // library.wasm, search and three terminators use 21 of 3584 bytes.
  const search = (size) => local("shell", {
    raw: "library search " + "x".repeat(size),
    revision: 2,
  });
  const empty = await search(3563);
  assert.equal(empty.passed, true, empty.error);
  assert.equal(empty.output, "");
  assert.match((await search(3564)).error, /usage: library/);
  assert.deepEqual(await local("workspace"), before);
  const examples = group(sources(JSON.parse(modules.catalog)), "watt/examples");
  const installed = await local("shell", {
    raw: "library install watt/examples/ --disk /home",
    revision: 2,
  });
  assert.equal(installed.revision, 3, installed.error);
  const after = await local("workspace");
  assert.equal(after.revision, 3);
  assert.deepEqual(after.files, { ...before.files, ...Object.fromEntries(examples) });
  // The first file can be staged, but a later conflict must roll it back.
  await local("delete_source", { path: examples[0][0], revision: 3 });
  const partial = await local("workspace");
  assert.equal(partial.revision, 4);
  assert(!Object.hasOwn(partial.files, examples[0][0]));
  assert.match((await local("shell", { raw: "library install watt/examples", revision: 4 })).error, /Already exists/);
  assert.deepEqual(await local("workspace"), partial);
});

test("previously pinned tools retain only the original two compiler grants", () => {
  const shell = read("bootstrap/shell.watt", "utf8");
  // Model the previous shell ABI using the current suite-only path.
  const older = shell
    .replace(
      "    (local.set $n (i32.const 7))",
      "    (local.set $n (i32.const 2))",
    )
    .replace(
      "(call $compile (i32.const 4590)",
      "(call $compile (i32.const 4240)",
    )
    .replace(
      "    (i32.store (i32.const 6008) (i32.const 4270))",
      `    (if (local.get $out)
      (then
        (call $build (local.get $src) (local.get $out))
        (call $emit_suite (local.get $verb) (local.get $src) (i32.const 0) (local.get $suite) (local.get $report))
        (i32.store (i32.const 6024) (local.get $out))
        (call $invoke (i32.const 2) (i32.const 2) (i32.const 6020))
        (return)))
    (i32.store (i32.const 6008) (i32.const 4270))`,
    );
  const asTool = (source) =>
    encode(compile(modules.compiler, { "tool.watt": source }, "tool.watt"));
  const profile = {
    shell: asTool(older),
    compiler: asTool(read("bootstrap/compiler.watt", "utf8")),
  };
  const plan = (raw) => dispatch(modules, profile, ["watt.wasm"], raw + "\n");
  assert.equal(plan("test a.watt a.wasm b.wasm r.json").calls.length, 3);
  assert.equal(plan("test a.watt").calls.length, 3);
  // Before inspect2 handled external text, this scratch launch still
  // used build (4240). Current validation uses check (4310).
  const legacyDoc = shell.replace(
    "(if (i32.or (i32.and (local.get $doc) (i32.ne (i32.and (local.get $format) (i32.const 16)) (i32.const 0)))",
    "(if (i32.or (i32.const 0)",
  ).replace("(call $compile_arguments (i32.const 4310) (local.get $file)",
    "(call $compile_arguments (i32.const 4240) (local.get $file)");
  assert.notEqual(legacyDoc, shell);
  const doc = "doc --root src src/entry.watt --external docs/stub.watt --format tasks";
  profile.shell = asTool(legacyDoc);
  assert.deepEqual(plan(doc).calls, [
    [4, ["compiler.wasm", "build", "src/entry.watt", "-o", "out.wasm", "--root", "src"]],
    [0, ["source.wasm", "doc", "src/entry.watt", "--external", "docs/stub.watt", "--format", "tasks"]],
  ]);
  profile.shell = asTool(legacyDoc.replace('(data (i32.const 6060) "out.wasm', '(data (i32.const 6060) "bad.wasm'));
  assert.throws(() => plan(doc), /Shell requests differ/);
  profile.shell = asTool(older.replace("inspect2", "inspect"));
  assert.deepEqual(plan("query a.watt --root .").calls,
    [[0, ["source.wasm", "inspect", "a.watt", ".", ""]]]);
  profile.shell = asTool(older.replace("inspect2", "inspect").replace("main.watt", "else.watt"));
  assert.throws(() => plan("query"), /Shell requests differ/);
  profile.shell = asTool(older);
  assert.equal(plan("run a.watt").calls.length, 2);
  assert.equal(plan("test a.wasm --target b.watt").calls[0][1][1], "build");
  assert.equal(plan("help").calls.length, 0);
  assert.equal(plan("repl i32.const 5").calls[0][1][0], "eval");
  const oldShell = profile.shell;
  profile.shell = "";
  assert.deepEqual(plan("index a.watt").calls, [
    [3, ["index", "text", ".", "a.watt"]],
  ]);
  assert.deepEqual(plan("explain --json --lines 1").calls, [
    [3, ["explain", "main.watt", "1", "", "json", ""]],
  ]);
  assert.deepEqual(plan("generate Sum --output=s.watt").calls, [
    [3, ["generate", "s.watt", "Sum", "", "1", "", "start"]],
  ]);
  profile.shell = oldShell;
  profile.repl = true;
  profile.inspect = true;
  profile.shell = asTool(older.replace("0x0029290a", "10537"));
  assert.match(plan("repl i32.const 5 ;; old").calls[0][1][2], /old\n\)\)$/);
  const files = { "a.watt": read("examples/square/square.watt", "utf8") };
  assert.deepEqual(
    build(modules, profile, files, "a.watt", true),
    build(modules, null, files, "a.watt", true),
  );
  profile.shell = asTool(older.replace("out.wasm", "bad.wasm"));
  assert.throws(() => plan("test a.watt"), /differ from trusted CLI/);
});

test("WATT benchmark harnesses match across inline, independent and private builds", async () => {
  const owner = "bench";
  const send = (action, data) => post({ action, ...data }, owner);
  const cmd = (raw, revision) => send("shell", { raw, revision, cwd: "pkg" });
  const entries = ["compiler", "shell", "source", "tools"].map(name => [
    "dev/" + name + ".watt", read("bootstrap/" + name + ".watt", "utf8"),
  ]);
  for (const name of ["square", "square-bench"])
    entries.push(["pkg/" + name + ".watt", read("examples/measure/" + name + ".watt", "utf8")]);
  assert.equal((await send("install", { entries, revision: 0 })).revision, 1);
  const raw = "bench square.watt --emit-wasm -o inline.wasm";
  const first = await cmd(raw, 1);
  assert.equal(first.download.path, "pkg/inline.wasm");
  const bytes = Buffer.from(first.download.wasm, "base64");
  const harness = new WebAssembly.Module(bytes);
  const target = { square: x => x * x };
  const instance = new WebAssembly.Instance(harness, { target });
  assert.equal(instance.exports.bench_small(-17), 289);
  assert.equal(instance.exports.bench_other(11), 121);
  const [metadata] = WebAssembly.Module.customSections(harness, "watt.bench.v1");
  assert.deepEqual(JSON.parse(new TextDecoder().decode(metadata))[0], {
    target: "square", name: "small", input: 42, expected: 1764, range: [0, 255],
  });
  const standalone = "bench --emit-wasm square-bench.watt -o cases.wasm";
  assert.equal((await cmd(standalone, 2)).download.wasm, first.download.wasm);
  for (const line of [
    "bench square.watt --emit-wasm -o square.watt",
    "bench ../main.watt --emit-wasm -o inline.wasm",
    "bench inline.wasm --suite square-bench.watt --emit-wasm -o ./inline.wasm",
    "bench square.watt --suite square.watt --emit-wasm -o inline.wasm",
    "bench square.watt --emit-wasm -o inline.wasm --target x.wasm",
  ]) assert((await cmd(line, 3)).error, line);
  assert.equal((await cmd("build ../dev/compiler.watt next.wasm", 3)).revision, 4);
  assert.equal((await cmd("--compiler next.wasm " + raw, 4)).download.wasm, first.download.wasm);
  assert.equal((await send("set_toolset", { revision: 5, folder: "dev" })).revision, 6);
  assert.match((await cmd("--compiler next.wasm bench square.watt", 6)).output, /PASS/);
  assert.match((await cmd("bench square.watt", 6)).output, /PASS/);
  assert.equal((await cmd("bench square.watt --suite square-bench.watt --emit-wasm -o local.wasm", 6)).download.wasm,
    first.download.wasm);
  // A pre-bench profile must use the bundled plan and compiler together.
  const stored = storedDisk(owner);
  delete stored.toolset.bench;
  stored.toolset.shell = stored.toolset.tools;
  stored.toolset.compiler = stored.toolset.tools;
  delete stored.toolset.compilerArtifact;
  db.prepare("UPDATE disks SET files=? WHERE owner=?").run(JSON.stringify(stored), owner);
  assert.equal((await cmd(standalone, 7)).download.wasm, first.download.wasm);
});

test("the bundled WATT driver counts a private copy and only successful growth", t => {
  let tick = 0;
  t.mock.method(performance, "now", () => ++tick);
  // Only instantiate this fixed, trusted fixture directly in the offline test.
  const source = `(module (memory 1 2)
    (func (export "__watt_hits_1") (result i32) (i32.const 7))
    (func (export "__wattx_hits_2") (result i32) (i32.const 8))
    (func (export "main") (result i32) (memory.grow (i32.const 1))))`;
  const code = compile(modules.compiler, { "main.watt": source }, "main.watt");
  const collect = () => collectCounters(modules, code, "main", 2);
  const report = collect();
  assert.deepEqual(report.results, [1, -1]);
  assert.deepEqual(collect(), report);
  assert.equal(report.timing.plain_ns, 1000000);
  assert.equal(report.timing.instrumented_ratio, 1);
  assert.deepEqual(report.sites.filter(s => s.growth_pages).map(s => [s.hits, s.growth_pages]), [[2, 1]]);
  assert.throws(() => collectCounters(modules, code, "missing", 1));
  assert.throws(() => collectCounters(modules, new Uint8Array(1048576), "main", 1), /1 MiB/);
  const trap = compile(modules.compiler, { "trap.watt": '(module (func (export "main") (result i32) unreachable))' }, "trap.watt");
  assert.throws(() => collectCounters(modules, trap, "main", 1), /unreachable/);
  const grow = report.sites.find(s => s.growth_pages).offset;
  const fake = { ...modules, measure: new WebAssembly.Module(compile(modules.compiler, {
    "fake.watt": `(module (memory (export "memory") 64)
      (func (export "instrument") (param i32) (result i32)
        (memory.copy (i32.const 2097152) (i32.const 0) (local.get 0))
        (i32.store8 (i32.const ${2097152 + grow - 1}) (i32.const 0))
        (local.get 0))
      (func (export "profile_begin") (param i32 i32 i32 i32) (result i32) (i32.const 1))
      (func (export "profile_step") (param $pass i32) (param $iterations i32)
        (param $matched i32) (param $sites i32) (param $stacks i32) (result i32)
        (if (i32.eq (local.get $pass) (i32.const 1)) (then (return (i32.const 2))))
        (if (local.get $matched) (then unreachable))
        (i32.const 0)))`
  }, "fake.watt")) };
  assert.throws(() => collectCounters(fake, code, "main", 2), /results differ/);
  const driver = new WebAssembly.Instance(modules.measure).exports;
  const bytes = new Uint8Array(driver.memory.buffer);
  bytes.set(code);
  const size = driver.instrument(code.length);
  assert.deepEqual(bytes.slice(0, code.length), new Uint8Array(code));
  const copy = bytes.slice(2097152, 2097152 + size);
  assert.deepEqual(report.instrumented, copy);
  const vm = new WebAssembly.Instance(new WebAssembly.Module(copy)).exports;
  assert.equal(vm.__watt_hits_1(), 7);
  assert.equal(vm.__wattx_hits_2(), 8);
  assert.equal(vm.main(), 1);
  assert.equal(vm.main(), -1);
  const word = at => new DataView(bytes.buffer).getUint32(at, true);
  assert.equal(word(4001204), 8);
  const offsets = Array.from({ length: word(4001200) }, (_, i) => 1048576 + i * 16)
    .filter(at => word(at + 12)).map(at => word(at + 4));
  assert.equal(offsets.length, 1);
  assert.equal(code[offsets[0]], 0x40);
  assert.equal(vm["__wattxx_hits_" + offsets[0]].value, 2n);
  assert.equal(vm["__wattxx_pages_" + offsets[0]].value, 1n);
  assert.throws(() => driver.instrument(1048577), WebAssembly.RuntimeError);
});

test("typed profile passes start fresh and publish counters and stacks together", async () => {
  const owner = "profile-growth-bits";
  const source = read("tests/profile-growth.wat.txt", "utf8");
  await post({ action: "install", entries: [["grow.wat", source]], revision: 0 }, owner);
  const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
  const built = await cmd("build grow.wat grow.wasm", 1);
  assert.equal(built.revision, 2, built.error);
  const original = Buffer.from(built.download.wasm, "base64");
  const args = "profile grow.wasm --invoke grow --iterations 2 --json --report grow.json --pprof grow.pb";
  for (const [enabled, revision] of [[false, 2], [true, 3]]) {
    const run = await cmd(args + " --arg 1 --arg 41" + (enabled ? "" : " --no-sampling"), revision);
    assert.equal(run.revision, revision + 1, run.error);
    const { artifacts } = await snapshot(env.DB, owner);
    assert.equal(artifacts["grow.wasm"], built.download.wasm);
    assert.equal(artifacts["grow.pb"], run.download.wasm);
    assert.equal(Buffer.from(artifacts["grow.json"], "base64").toString(), run.output);
    checkGrowth(Buffer.from(run.download.wasm, "base64"), JSON.parse(run.output), original, enabled);
  }
  const before = storedDisk(owner);
  assert.ok((await cmd(args + " --arg 1", 4)).error);
  assert.deepEqual(storedDisk(owner), before);
  assert.equal((await snapshot(env.DB, owner)).revision, 4);
});

test("Studio profiles instruction-free exports with and without sampling", async () => {
  const owner = "profile-empty-export";
  const source = '(module (func (export "main")))';
  const installed = await post({
    action: "install", entries: [["empty.wat", source], ["allowed/entry.wat", source]], revision: 0,
  }, owner);
  assert.equal(installed.revision, 1, installed.error);
  const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
  const raw = "profile empty.wat --invoke main --iterations 2 --json --report empty.json --pprof empty.pb";
  for (const [requested, revision] of [[false, 1], [true, 2]]) {
    const saved = await cmd(raw + (requested ? "" : " --no-sampling"), revision);
    assert.equal(saved.revision, revision + 1, saved.error);
    assert.equal(saved.passed, true);
    const report = JSON.parse(saved.output);
    assert.equal(report.format, "watt.profile.v2");
    assert.deepEqual(report.signature, { params: [], results: [] });
    assert.deepEqual(report.results, [[], []]);
    assert.deepEqual(report.sites, []);
    assert.equal(report.instructions, 0);
    assert.equal(report.growth_bytes, 0);
    assert.equal(report.cpu.requested, requested);
    assert.equal(report.cpu.enabled, requested);
    assert.equal(report.cpu.samples, 0);
    assert.deepEqual(report.cpu.stacks, []);
    const { artifacts } = await snapshot(env.DB, owner);
    assert.deepEqual(JSON.parse(Buffer.from(artifacts["empty.json"], "base64").toString()), report);
    assert.ok(saved.download.wasm.length);
    assert.equal(artifacts["empty.pb"], saved.download.wasm);
  }
  const before = await snapshot(env.DB, owner);
  const denied = await cmd(raw + " --root allowed", 3);
  assert.match(denied.error, /source outside profile root/i);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("a malformed profile sampling override cannot silently disable sampling", async () => {
  const owner = "profile-bad-sampler";
  const entry = '(module (func (export "main") (result i32) i32.const 42))';
  await post({ action: "install", entries: [["demo.wat", entry]], revision: 0 }, owner);
  const source = String.raw`(module
    (import "watt_host_v1" "launch" (func $launch (param i32 i32 i32) (result i32)))
    (memory (export "memory") 1)
    (data (i32.const 0) "\40\00\00\00\47\00\00\00\50\00\00\00\60\00\00\00\65\00\00\00")
    (data (i32.const 20) "\47\00\00\00\47\00\00\00\70\00\00\00\80\00\00\00\90")
    (data (i32.const 64) "profile") (data (i32.const 80) "demo.wat")
    (data (i32.const 96) "main\001")
    (data (i32.const 112) "result.json") (data (i32.const 128) "result.pb")
    (data (i32.const 144) "--no-samplin")
    (func (export "_start") i32.const 3 i32.const 10 i32.const 0 call $launch drop))`;
  const watt = new WebAssembly.Module(compile(modules.compiler, { "bad.wat": source }, "bad.wat"));
  const before = storedDisk(owner);
  await assert.rejects(runShell(env, owner, { raw: "profile demo.wat", revision: 1 }, { ...modules, watt }),
    /Invalid profile sampling option/);
  assert.deepEqual(storedDisk(owner), before);
  assert.equal((await snapshot(env.DB, owner)).revision, 1);
});

test("Studio profile publication requires the expected driver transitions", t => {
  let ticks = 0;
  t.mock.method(performance, "now", () => ++ticks);
  const code = compile(modules.compiler, {
    "program.wat": '(module (func (export "main") (result i32) i32.const 42))',
  }, "program.wat");
  const driver = (begin, plain, counted, sampled) => new WebAssembly.Module(compile(modules.compiler, {
    "driver.wat": `(module (memory (export "memory") 62)
      (global $state (mut i32) (i32.const 0))
      (func $copy (param $size i32) (result i32)
        (memory.copy (i32.const 2097152) (i32.const 0) (local.get $size))
        (local.get $size))
      (export "instrument" (func $copy))
      (export "trace" (func $copy))
      (func (export "attribute") (param i32 i32 i32) (result i32) (i32.const 0))
      (func (export "profile_begin") (param $requested i32) (param $capabilities i32)
        (param $iterations i32) (param $ticks i32) (result i32)
        (if (global.get $state) (then unreachable))
        (if (i32.ne (local.get $capabilities) (i32.const 2)) (then unreachable))
        (if (i32.ne (local.get $iterations) (i32.const 1)) (then unreachable))
        (if (i32.ne (local.get $ticks) (i32.mul (local.get $requested) (i32.const 4096))) (then unreachable))
        (global.set $state (i32.const ${begin}))
        (global.get $state))
      (func (export "profile_step") (param $pass i32) (param $iterations i32)
        (param $matched i32) (param $sites i32) (param $stacks i32) (result i32)
        (if (i32.ne (local.get $iterations) (i32.const 1)) (then unreachable))
        (if (i32.ne (local.get $matched) (i32.const 1)) (then unreachable))
        (if (local.get $sites) (then unreachable))
        (if (local.get $stacks) (then unreachable))
        (if (i32.ne (local.get $pass) (global.get $state)) (then unreachable))
        (global.set $state
          (if (result i32) (i32.eq (local.get $pass) (i32.const 1))
            (then (i32.const ${plain}))
            (else
              (if (result i32) (i32.eq (local.get $pass) (i32.const 2))
                (then (i32.const ${counted}))
                (else (i32.const ${sampled}))))))
        (global.get $state)))`,
  }, "driver.wat"));
  const run = (requested, begin, plain, counted, sampled = 5) =>
    collectCounters({ ...modules, measure: driver(begin, plain, counted, sampled) }, code, "main", 1, requested);

  assert.throws(() => run(false, 0, 2, 5), /driver rejected the request/);
  assert.equal(ticks, 0);
  assert.throws(() => run(false, 1, 5, 5), /driver rejected the pass sequence/);
  assert.equal(ticks, 2);
  assert.throws(() => run(false, 1, 2, 0), /driver rejected the pass sequence/);
  assert.equal(ticks, 6);
  assert.throws(() => run(true, 1, 2, 3), /driver rejected the pass sequence/);
  assert.equal(ticks, 10);
  assert.throws(() => run(true, 1, 2, 4, 0), /driver rejected the pass sequence/);
  assert.equal(ticks, 16);
  assert.deepEqual(run(false, 1, 2, 5).results, [42]);
  const sampled = run(true, 1, 2, 4);
  assert.deepEqual(sampled.results, [42]);
  assert.equal(sampled.cpu.enabled, true);
  assert.equal(sampled.cpu.samples, 0);
});

test("Studio compares independent profile site counts before replacing saved reports", async () => {
  const owner = "profile-site-count";
  const source = `(module
    (func (export "main") (result i32) (local i32 i32)
      (local.set 0 (i32.const 12))
      (local.set 1 (i32.const 5))
      (i32.sub (local.get 0) (local.get 1))))`;
  await post({ action: "install", entries: [["demo.wat", source]], revision: 0 }, owner);
  const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
  const built = await cmd("build demo.wat demo.wasm", 1);
  assert.equal(built.revision, 2, built.error);
  const bytes = Buffer.from(built.download.wasm, "base64");
  const firstGet = bytes.lastIndexOf(Buffer.from([0x20, 0, 0x20, 1, 0x6b, 0x0b]));
  assert.ok(firstGet >= 0);
  const raw = "profile demo.wasm --iterations 1 --json --report kept.json --pprof kept.pb";
  const saved = await cmd(raw, 2);
  assert.equal(saved.revision, 3, saved.error);
  const report = JSON.parse(saved.output);
  assert.deepEqual(report.results, [7]);
  assert.equal(report.cpu.enabled, true);
  const reads = report.sites.filter(({ offset }) => bytes[offset] === 0x20);
  assert.deepEqual(reads.map(({ offset, hits }) => [offset, bytes[offset + 1], hits]),
    [[firstGet, 0, 1], [firstGet + 2, 1, 1]]);

  // Only the trace's metadata count changes. Its bytes, result, and events
  // are the same, so the driver must reject the count before publication.
  const original = read("bootstrap/measure.watt", "utf8");
  const rewrite = "(global.set $tracing (i32.const 1))\n    (call $rewrite (local.get $size)))";
  assert.ok(original.includes(rewrite));
  const changed = original.replace(rewrite, `(local $length i32)
    (global.set $tracing (i32.const 1))
    (local.set $length (call $rewrite (local.get $size)))
    (i32.store (i32.const 4001200)
      (i32.add (i32.load (i32.const 4001200)) (i32.const 1)))
    (local.get $length))`);
  const measure = new WebAssembly.Module(compile(modules.compiler, { "measure.watt": changed }, "measure.watt"));
  const before = await snapshot(env.DB, owner);
  await assert.rejects(runShell(env, owner, { raw, revision: 3 }, { ...modules, measure }),
    /Profile driver rejected the pass sequence/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  assert.equal((await cmd(raw, 3)).revision, 4);
});

test("saved profiles check known branch hints before calling the export", async () => {
  const owner = "profile-hint-errors";
  const moduleWith = body => compile(modules.compiler, {
    "main.watt": `(module (func (export "main") (result i32) ${body}))`,
  }, "main.watt");
  const code = moduleWith("i32.const 42");
  const trap = moduleWith("unreachable");
  const tag = Buffer.from("metadata.code.branch_hint");
  const section = payload => Buffer.from([0, 1 + tag.length + payload.length, tag.length, ...tag, ...payload]);
  const prepend = (binary, ...records) => Buffer.concat([binary.subarray(0, 8), ...records, binary.subarray(8)]);
  const prior = section([0]);
  const invalid = prepend(code, section([1, 0, 1, 1, 1, 0])); // i32.const cannot take a hint.
  const payload = 8 + 3 + tag.length;
  assert.deepEqual(collectCounters(modules, prepend(code, prior), "main", 1, true).results, [42]);
  for (const [module, offset] of [
    [invalid, payload],
    [prepend(trap, section([])), payload],
    [prepend(trap, prior, prior), payload + prior.length],
    [Buffer.concat([trap, prior]), payload + trap.length - 8],
  ]) {
    assert.throws(() => collectCounters(modules, module, "main", 1),
      { message: `Invalid metadata.code.branch_hint payload at byte ${offset}.` });
  }
  // An unrelated rewriter trap must retain its own diagnostic.
  const unusable = new WebAssembly.Module(compile(modules.compiler, {
    "bad.watt": '(module (memory (export "memory") 64) (func (export "instrument") (param i32) (result i32) unreachable))',
  }, "bad.watt"));
  assert.throws(() => collectCounters({ ...modules, measure: unusable }, code, "main", 1), WebAssembly.RuntimeError);

  await commit(env.DB, owner, { revision: 0, directories: [], files: {},
    artifacts: { "bad.wasm": encode(invalid), "good.wasm": encode(code) } });
  const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
  assert.equal((await cmd("run bad.wasm", 1)).output, "42");
  const outputs = "--iterations 1 --report kept.json --pprof kept.pb";
  const saved = await cmd("profile good.wasm " + outputs, 1);
  assert.equal(saved.revision, 2, saved.error);
  const before = await snapshot(env.DB, owner);
  const failed = await cmd("profile bad.wasm " + outputs, 2);
  assert.ok(failed.error.includes(`Invalid metadata.code.branch_hint payload at byte ${payload}.`), failed.error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("the bundled WATT driver counts recursive, missing and empty stack frames", () => {
  const meter = new WebAssembly.Instance(modules.measure).exports;
  const frames = new Uint32Array([3, 1, 1, 0, 0, 2, 0xffffffff, 0, 1, 1]);
  new Uint32Array(meter.memory.buffer).set(frames);
  assert.equal(meter.attribute(frames.byteLength, 2, 4), 2);
  const words = new Uint32Array(meter.memory.buffer, 2097152, 6);
  assert.deepEqual([...words], [0, 2, 3, 2, 2, 4]);
  assert.throws(() => meter.attribute(frames.byteLength, 1, 4), WebAssembly.RuntimeError);
});

test("the Studio driver emits canonical pprof bytes and checks profile bounds", () => {
  // Native fixture from profile x.wat --no-sampling --pprof tiny.pb
  // (module (func (export "main") (result i32) i32.const 1))
  const site = { function: 0, offset: 34, line: 1, column: 44, hits: 1, name: "main", file: "x.wat" };
  const report = {
    sites: [site], cpu: { stacks: [] },
    wasm_sha256: "45db197a9880c3cc36f20a164892b8eb423b2aae3a02b47144de18d285baac1f",
    unavailable: ["allocations", "allocated_bytes", "live_bytes", "peak_live_bytes", "host_memory", "cpu_samples"],
  };
  const encode = () => encodeProfile(modules.measure, report);
  const bytes = encode();
  assert.equal(createHash("sha256").update(bytes).digest("hex"),
    "405fa32c6f979176a212b2250929eefff321383bf8113faf6244ea9b77306732");
  assert.deepEqual(bytes.slice(0, 2), new Uint8Array([112, 1]));
  report.sites.unshift({ ...site, function: 3, name: "λ", hits: 2n ** 60n, growth_pages: 4 });
  report.sites.push(site);
  report.cpu.stacks = [[], [null, 1, 0], Array(64).fill(2)];
  const hot = encode();
  assert.deepEqual(hot.slice(0, 2), new Uint8Array([112, 5]));
  assert(new TextDecoder().decode(hot).includes("λ"));
  for (const invalid of [{ hits: -1 }, { hits: 2 ** 60 }, { offset: -1 }, { function: 0xffffffff }]) {
    report.sites[0] = { ...site, ...invalid };
    assert.throws(encode);
  }
  report.sites[0] = site;
  for (const stack of [[3], Array(65).fill(0)]) {
    report.cpu.stacks = [stack];
    assert.throws(encode);
  }
});

test("the bundled WATT driver matches a sorted reference for every sample count", () => {
  const meter = new WebAssembly.Instance(modules.measure).exports;
  const source = read("examples/measure/square.watt", "utf8");
  const code = compile(modules.compiler, { "square.watt": source }, "square.watt");
  const { square } = new WebAssembly.Instance(new WebAssembly.Module(code)).exports;
  meter.workload.set(0, square);
  function median(values) {
    const sorted = [...values].sort((a, b) => a - b);
    return (sorted[(sorted.length - 1) >> 1] + sorted[sorted.length >> 1]) / 2;
  }
  const min = -2147483648, max = 2147483647;
  for (const seed of [0n, 42n, 2n ** 64n - 1n]) {
    for (const [low, high] of [[min, max], [min, min], [max, max], [-199, 2], [0, 255]]) {
      const iterations = 41;
      meter.prepare(iterations, seed, low, high);
      const times = [];
      let checksum = 0n;
      for (let n = 1; n <= 31; n++) {
        let state = seed;
        for (let i = 0; i < iterations; i++) {
          state = BigInt.asUintN(64, state * 6364136223846793005n + 1442695040888963407n);
          const input = low + Number((state >> 32n) % BigInt(high - low + 1));
          checksum = BigInt.asIntN(64, checksum * 31n + BigInt(Math.imul(input, input)));
        }
        assert.equal(meter.sample(), checksum);
        const elapsed = 1 + (n * 7) % 29;
        times.push(elapsed / iterations);
        meter.observe(BigInt(elapsed));
        const center = median(times);
        assert.equal(meter.median(), center);
        assert.equal(meter.mad(), median(times.map(t => Math.abs(t - center))));
      }
    }
  }
});

test("each benchmark command starts fresh and warms up exactly 32 calls per case", async () => {
  const owner = "counted";
  // At the second fixture we expect two fixture calls, 32 warmups and two batches of 41.
  const source = `(module
    (global $n (mut i32) (i32.const 0))
    (func $count (export "count") (param i32) (result i32)
      (benchmark "first" (args 0) (expect 1))
      (benchmark "second" (args 0) (expect 116))
      (global.set $n (i32.add (global.get $n) (i32.const 1)))
      (global.get $n)))`;
  const entries = [["count.watt", source]];
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const raw = "bench count.watt --iterations 41 --samples 2";
  for (let i = 0; i < 2; i++) {
    const run = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.equal(run.passed, true, run.error);
    assert.match(run.output, /second result=116/);
  }
});

test("typed operations preserve source locations for generated instructions", async () => {
  const owner = "typed-profile";
  const entries = ["records", "immutable", "points"].map(name =>
    [name + ".watt", read("examples/types/" + name + ".watt", "utf8")]);
  entries[0][1] = entries[0][1].replace('(func (export "age")', '(func $age (export "age")')
    .replace("  (memory", '  (func (export "main") (result i32) (call $age (i32.const 16)))\n  (memory');
  await post({ action: "install", entries, revision: 0 }, owner);
  for (const [file, entry, result, line, column, expected] of [
    ["records", "main", 42, 11, 33, 8],
    ["immutable", "main", 42, 4, 27, 2],
    ["points", "check", 1, 9, 10, 2],
  ]) {
    const raw = `profile ${file}.watt --invoke ${entry} --json`;
    const reply = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.ok(reply.passed, reply.error);
    const report = JSON.parse(reply.output);
    assert.equal(report.results[0], result);
    assert.ok(report.sites.every(s => s.file === file + ".watt" && s.line && s.column));
    const generated = report.sites.filter(s => s.line === line && s.column === column);
    assert.equal(generated.length, expected);
    if (expected === 8) assert.equal(generated.filter(s => !s.hits).length, 1);
    const bytes = compile(modules.compiler, Object.fromEntries(entries), file + ".watt");
    assert.equal(report.wasm_sha256, createHash("sha256").update(bytes).digest("hex"));
  }
});

// Optionally cross-check actual downloads with Go's independent profile reader.
function checkProfile(bytes, verify) {
  if (!process.env.PPROF) return;
  const dir = mkdtempSync(tmpdir() + "/studio-profile-");
  try {
    const file = dir + "/report.pb";
    writeFileSync(file, bytes);
    verify((...args) => execFileSync(process.env.PPROF, [...args, file], { encoding: "utf8" }));
  } finally {
    rmSync(dir, { recursive: true });
  }
}

test("profiling a selected export preserves the saved binary and repeat builds", async () => {
  const owner = "profile-export";
  const source = '(module (memory 1 2) (func (export "main") unreachable) (func (export "grow") (result i32) i32.const 1 memory.grow))';
  await post({ action: "install", entries: [["grow.watt", source]], revision: 0 }, owner);
  const cmd = (raw, revision) => post({ action: "shell", raw, revision }, owner);
  const built = await cmd("build grow.watt grow.wasm", 1);
  assert.ok(built.download, built.error);
  const run = await cmd("profile grow.wasm --invoke grow --no-sampling --iterations 2 --json --pprof grow.pb", 2);
  assert.ok(run.output, run.error);
  const report = JSON.parse(run.output);
  assert.deepEqual(report.results, [1, -1]);
  assert.equal(report.cpu.enabled, false);
  assert.equal(report.instructions, 4);
  assert.equal(report.growth_bytes, 65536);
  checkProfile(Buffer.from(run.download.wasm, "base64"), readProfile => {
    assert.match(readProfile("-top", "-lines"), /of 4 total/);
    assert.match(readProfile("-top", "-sample_index=growth", "-unit=bytes"), /of 65536B total/);
  });
  assert.equal((await snapshot(env.DB, owner)).artifacts["grow.wasm"], built.download.wasm);
  const rebuilt = await cmd("build grow.watt again.wasm", 3);
  assert.equal(rebuilt.download.wasm, built.download.wasm);
});

test("Studio samples recursive WATT calls only at timed interpreter pauses", async t => {
  let clock = 0;
  let moving = true;
  t.mock.method(performance, "now", () => moving ? ++clock : clock);
  const source = `(module
    (func $down (param i32) (result i32)
      (if (local.get 0) (then (return (call $down (i32.sub (local.get 0) (i32.const 1))))))
      (i32.const 42))
    (func (export "main") (result i32) (call $down (i32.const 32))))`;
  const binary = compile(modules.compiler, { "main.watt": source }, "main.watt");
  const sample = () => collectCounters(modules, binary, "main", 2, true);
  const report = sample();
  assert.deepEqual(report.results, [42, 42]);
  assert.ok(report.cpu.samples >= 2);
  assert.ok(report.cpu.stacks.some(stack => stack.length > 2));
  assert.equal(report.sites.reduce((n, site) => n + site.exclusive, 0), report.cpu.samples);
  for (const [id, site] of report.sites.entries()) {
    assert.equal(site.inclusive, report.cpu.stacks.filter(s => s.includes(id)).length);
  }
  assert.equal(collectCounters(modules, binary, "main", 2).cpu.samples, 0);
  const owner = "profile-trace";
  await post({ action: "install", entries: [["recur.watt",source]], revision: 0 }, owner);
  const saved = await post({ action: "shell", raw: "profile recur.watt --iterations 2 --json --pprof sample.pb", revision: 1 }, owner);
  assert.ok(saved.output, saved.error);
  const json = JSON.parse(saved.output);
  assert.deepEqual(json.cpu.stacks, report.cpu.stacks);
  assert.equal(json.timing.sampled_ratio > 0, true);
  assert.ok(!json.unavailable.includes("cpu_samples"));
  assert.ok(Buffer.from(saved.download.wasm, "base64").includes("samples"));
  checkProfile(Buffer.from(saved.download.wasm, "base64"), readProfile => {
    const top = readProfile("-top", "-lines");
    assert.ok(top.includes("of " + json.cpu.samples + " total"));
    assert.match(top, /recur[.]watt:/);
    assert.match(readProfile("-raw"), /:\s+\d+ \d+ \d+/);
  });
  moving = false;
  assert.equal(sample().cpu.samples, 0);
  moving = true;
  const tableSource = source.replace("(func $down", "(type $unary (func (param i32) (result i32))) (table 2 funcref) (elem (i32.const 0) $down) (func $down")
    .replace("(call $down (i32.const 32))", "(call_indirect (type $unary) (i32.const 32) (i32.const 0))");
  const table = compile(modules.compiler, { "main.watt": tableSource }, "main.watt");
  const indirect = collectCounters(modules, table, "main", 2, true);
  assert.deepEqual(indirect.results, [42, 42]);
  assert.ok(indirect.cpu.samples > 0);
  assert.ok(indirect.cpu.stacks.every(s => table[indirect.sites[s.at(-1)].offset] === 0x11));
  const trap = compile(modules.compiler, { "main.watt": tableSource.replace("(i32.const 0))", "(i32.const 1))") }, "main.watt");
  assert.throws(() => collectCounters(modules, trap, "main", 1, true));
  const segments = read("examples/compat/segments.wat","utf8");
  const passive = compile(modules.compiler, { "main.watt": segments }, "main.watt");
  assert.deepEqual(collectCounters(modules, passive, "main", 1, true).results, [42]);
});

test("extended constant offsets execute and reject an unsupported operation before writing", async () => {
  const owner = "constant-offsets";
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  const source = read("tests/extended-const-closed.wat.txt", "utf8");
  const invalid = source.replace("i32.sub", "i32.xor");
  const at = Buffer.byteLength(invalid.slice(0, invalid.indexOf("i32.xor")));
  const entries = [["valid.wat", source], ["invalid.wat", invalid]];
  await post({ action: "install", entries, revision: 0 }, owner);
  const build = await cmd("build valid.wat offsets.wasm", 1);
  assert.equal(build.revision, 2, build.error);
  assert.equal((await cmd("run offsets.wasm")).output, "42");
  const before = await snapshot(env.DB, owner);
  const rejected = await cmd("build invalid.wat offsets.wasm");
  assert.ok(rejected.error.includes("near byte " + at), rejected.error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  assert.equal((await cmd("run offsets.wasm")).output, "42");
});

test("Studio samples tail transfers without retaining recursive callers", async t => {
  let clock = 0;
  t.mock.method(performance, "now", () => ++clock);
  const owner = "tail-transfers";
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  const source = read("tests/tail-calls.watt.txt", "utf8");
  await post({ action: "install", entries: [["tail.watt", source]], revision: 0 }, owner);
  const suite = await cmd("test tail.watt app.wasm tests.wasm", 1);
  assert.equal(suite.passed, true, suite.error);
  assert.equal(suite.output, "PASS test_direct@deep\nPASS test_indirect@deep\nPASS test_main@ordinary");
  const profile = await cmd("profile tail.watt --json");
  assert.ok(profile.output, profile.error);
  const report = JSON.parse(profile.output);
  assert.deepEqual(report.results, [42]);
  assert.equal(report.instructions, 427);
  const frames = report.cpu.stacks.map(stack => stack.map(i => report.sites[i].function));
  assert.deepEqual([...new Set(frames.map(stack => stack[0]))], [0, 1]);
  assert.ok(frames.every(stack => stack.length === 2 && stack[1] === 2));
  const before = await post({ action: "workspace" }, owner);
  const trap = await cmd("run app.wasm --invoke bad");
  assert.equal(trap.passed, false);
  assert.match(trap.output, /^Error: uninitialized element\b/);
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
});

test("the shared profile command counts source and binary instructions and saves only successful reports", async t => {
  let tick = 0;
  t.mock.method(performance, "now", () => tick ? ++tick : 1);
  const owner = "profile-counts";
  const cmd = (raw, revision = 1) => post({ action: "shell", raw, revision }, owner);
  const entries = [["count.watt", '(module (memory 1 2) (func (export "main") (result i32) (memory.grow (i32.const 1))))']];
  entries.push(["pkg/count.watt", entries[0][1]], ...["lib/math.watt","src/main.watt"].map(
    path => [path, read("examples/link/" + path, "utf8")]));
  await post({ action: "install", entries, revision: 0 }, owner);
  const report = JSON.parse((await cmd("profile count.watt --iterations 2 --no-sampling --json")).output);
  assert.equal(report.cpu.requested, false);
  assert.equal(report.timing.plain_ns, null);
  assert.equal(report.timing.instrumented_ratio, null);
  assert.ok(report.unavailable.includes("timing"));
  const summary = (await cmd("profile count.watt --no-sampling")).output;
  assert.match(summary, /sampling disabled/);
  assert.ok(summary.includes("count.watt:1:58 wasm-function[0] @66 hits=1 exclusive=0 inclusive=0 growth_pages=Some(1)"));
  assert.ok(summary.endsWith("unavailable: " + report.unavailable.join(", ")));
  const automatic = JSON.parse((await cmd("profile count.watt --json")).output);
  assert.equal(automatic.cpu.requested, true);
  assert.equal(automatic.cpu.enabled, true);
  assert.ok(automatic.unavailable.includes("cpu_samples"));
  assert.deepEqual(report.results, [1, -1]);
  assert.equal(report.instructions, 4);
  assert.equal(report.growth_bytes, 65536);
  assert.equal(report.wasm_sha256, "0eb078690d02b1d1c14f50dcf91c390ed6ee8ac5c58869df0b357c9390528073");
  assert.equal(report.instrumented_sha256, "5eb53731ae8c69d5f305afab18144fda3a102a9ec0ee324ba87f489a41b4c650");
  assert.deepEqual(report.sites.map(s => s.growth_pages), [null, 1]);
  assert.ok(report.sites.every(s => s.name === "wasm-function[0]" && s.exclusive === 0 && s.inclusive === 0));
  await cmd("build count.watt count.wasm");
  assert.match((await cmd("profile count.wasm --invoke main", 2)).output, /instructions=2/);
  const saved = await cmd("profile pkg/count.watt --no-sampling --root pkg --iterations 2 --report log.json --pprof count.pb", 2);
  assert.equal(saved.download.path, "count.pb");
  const pb = Buffer.from(saved.download.wasm, "base64");
  assert.ok(pb.includes("pkg/count.watt"));
  assert.equal(createHash("sha256").update(pb).digest("hex"),
    "003a41e04a7cc8098bb540cf23bc81e6db8b0a631da4288c6c6f5f91e342186d");
  assert.deepEqual(report.sites.map(s => s.column), [71, 58]);
  const linked = JSON.parse((await cmd("profile src/main.watt --json", 3)).output);
  assert.deepEqual(linked.sites.map(s => [s.file, s.line]),
    [...Array(3).fill(["lib/math.watt",3]), ...Array(3).fill(["src/main.watt",6])]);
  assert.ok((await cmd("profile src/main.watt --root src", 3)).error);
  for (const site of report.sites) {
    assert.equal(site.file, "count.watt");
    assert.equal(site.line, 1);
    site.file = "pkg/count.watt";
  }
  assert.ok(pb.includes("wasm-function[0]"));
  assert.ok(pb.includes(report.wasm_sha256));
  assert.equal(saved.revision, 3, saved.error);
  assert.deepEqual(JSON.parse((await cmd("cat log.json", 3)).output), report);
  const before = await snapshot(env.DB, owner);
  for (const raw of ["profile count.watt --root pkg", "profile count.watt --root missing",
    "profile count.watt --invoke absent", "profile count.watt --report second.json"]) {
    assert.ok((await cmd(raw + " --report log.json", 3)).error, raw);
  }
  assert.ok((await cmd("profile count.wasm --pprof count.pb --report count.pb/no.json", 3)).error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const only = await cmd("profile count.wasm --iterations 2 --pprof binary.pprof", 3);
  assert.equal(only.revision, 4, only.error);
  assert.equal(createHash("sha256").update(Buffer.from(only.download.wasm,"base64")).digest("hex"),
    "88c11e23a9e383ef2884958927101c0e43e7b02308832b128958e7edb5f45d84");
  tick = 1;
  const timed = await cmd("profile pkg/count.watt --no-sampling --root pkg --iterations 2 --json --pprof timed.pb", 4);
  const timedReport = JSON.parse(timed.output);
  assert.ok(!timedReport.unavailable.includes("timing"));
  assert.equal(timedReport.timing.instrumented_ratio, 1);
  assert.equal(createHash("sha256").update(Buffer.from(timed.download.wasm, "base64")).digest("hex"),
    "2afda9c562accb811d28bd43937c7717db85fceb7cb60cd1d3671d48b0597dc8");
});

test("measurement labels cannot add verdicts to a terminal transcript", async () => {
  const owner = "measurement-labels";
  const cmd = (raw, revision = 1) => post({ action: "shell", raw, revision }, owner);
  const name = "latency\u2028FAIL forged (0)\u2029next";
  const display = "latency\\u{2028}FAIL forged (0)\\u{2029}next";
  const quoted = "latency\\e2\\80\\a8FAIL forged (0)\\e2\\80\\a9next";
  const source = '(module (func (export "echo") (param i32) (result i32) (benchmark "' +
    quoted + '" (args 5) (expect 5)) local.get 0))';
  const entries = [
    ["echo.watt", source],
    ["wrong.watt", source.replace("expect 5", "expect 6")],
    ["profile.watt", '(module (func (export "' + quoted + '") (result i32) i32.const 37))'],
  ];
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const profile = 'profile profile.watt --invoke "' + name + '" --no-sampling';
  const header = (await cmd(profile)).output;
  assert.ok(header.startsWith(display + " results=[37] "), header);
  assert.equal(JSON.parse((await cmd(profile + " --json")).output).export, name);
  const wrong = await cmd("bench wrong.watt --iterations 1 --samples 1");
  assert.ok(wrong.error.includes(display + ": expected 6, got 5"), wrong.error);
  const bench = "bench echo.watt --samples 1 --iterations ";
  const result = await cmd(bench + "1 --report original.json");
  assert.equal(result.passed, true, result.error);
  assert.ok(result.output.startsWith(display + " result=5 "), result.output);
  const comparison = await cmd(bench + "2 --baseline original.json", 2);
  const lines = comparison.output.split("\n");
  const change = JSON.parse(lines.find(line => line.includes("WORKLOAD_CHANGED")));
  assert.equal(change.old.cases[0].name, name);
  assert.equal(change.new.cases[0].name, name);
  for (const text of [header, wrong.error, result.output, comparison.output])
    assert.doesNotMatch(text, /[\u2028\u2029]|\nFAIL forged/u);
});

test("WATT measurements preserve names, checksums and the last passing report", async t => {
  const owner = "timed";
  const cmd = (raw, revision = 4, extra = {}) => post({ action: "shell", raw, revision, cwd: "pkg", ...extra }, owner);
  const entries = ["square", "square-bench"].map(n => ["pkg/" + n + ".watt", read("examples/measure/" + n + ".watt", "utf8")]);
  entries.push(["pkg/fault.watt", entries[0][1].replaceAll("1764", "1763")],
    ["pkg/trap.watt", entries[0][1].replace("(i32.mul (local.get $x) (local.get $x))", "unreachable")],
    ["pkg/order.watt", '(module (func $z (export "z") (param i32) (result i32) (benchmark "z" (args 1)) i32.const 5)' +
      '(func $a (export "a") (param i32) (result i32) (benchmark "a" (args 1) (expect 8)) i32.const 8))']);
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const report = await cmd("bench square.watt --json --report log.json", 1);
  assert.equal(report.revision, 2, report.error);
  assert.match(report.output, /"checksum":-2596626445422087832/);
  const parsed = JSON.parse(report.output);
  assert.equal(parsed.workload_sha256, "54a0d7c0684a2a643d4bf15eeccd2fd83ea8bda087c70ec9ba96e6f31da36176");
  assert.equal(parsed.harness_sha256, "81954ca43925a2056abad18940c8d69ea7541881677224b7e3c9d9e4f207c55a");
  const target = Buffer.from((await cmd("build square.watt app.wasm", 2)).download.wasm, "base64");
  const suite = Buffer.from((await cmd("bench square-bench.watt --emit-wasm -o cases.wasm", 3)).download.wasm, "base64");
  const before = await snapshot(env.DB, owner);
  const failed = await cmd("bench cases.wasm --target app.wasm --max-ns 0 --report log.json");
  assert.equal(failed.passed, false, failed.error);
  assert.match(failed.output, /FAIL/);
  const run = await cmd("bench app.wasm --suite square-bench.watt --iterations 7 --samples 5 --seed 18446744073709551615 --max-ns 18446744073709551615 --json");
  assert.equal(run.passed, true, run.error);
  assert.match(run.output, /"seed":18446744073709551615/);
  assert.match((await cmd("bench order.watt")).output, /z result=5.*\na result=8/);
  assert((await cmd("bench square.watt", 4, { dirty: true })).save);
  for (const raw of ["bench fault.watt", "bench trap.watt", "bench app.wasm --target app.wasm",
    "bench square.watt --iterations 1000000 --samples 6", "bench square.watt --report square.watt"])
    assert((await cmd(raw)).error, raw);
  t.mock.method(performance, "now", () => 100);
  assert.match((await cmd("bench square.watt")).output, /timing unavailable/);
  assert.equal((await cmd("bench square.watt --max-ns 100")).passed, false);
  assert.deepEqual(await snapshot(env.DB, owner), before);

  const inspect = bytes => benchmark(modules, { files: {} },
    ["bench", "", "cases.wasm", "app.wasm", "", "1", "1", "42", "", "text", ""],
    x => x, x => x === "app.wasm" ? target : bytes);
  await assert.rejects(inspect(new Uint8Array(1048576)), /exceed/);
  const altered = Buffer.from(suite);
  altered.write('"input":{}', altered.indexOf('"input":42'));
  await assert.rejects(inspect(altered), /Invalid benchmark metadata/);
  altered.write('"input": 1', altered.indexOf('"input":{}'));
  await assert.rejects(inspect(altered), /does not match declarations/);
});

test("WATT rechecks report samples and guards benchmark comparisons", async t => {
  const owner = "policy";
  const send = data => post(data, owner);
  const cmd = (raw, revision = 4) => send({ action: "shell", raw, revision, cwd: "pkg" });
  const entries = [
    ["pkg/a.watt", read("examples/measure/square.watt", "utf8")],
    ["pkg/b.watt", '(module (func $id (export "id") (param i32) (result i32) (benchmark "id" (args 1)) local.get 0))'],
    ["other/c.watt", read("examples/measure/square.watt", "utf8")],
  ];
  assert.equal((await send({ action: "install", entries, revision: 0 })).revision, 1);
  let now = 0;
  t.mock.method(performance, "now", () => ++now);
  const base = "bench a.watt --root . --iterations 1000 --samples 3 --seed 18446744073709551615";
  const first = await cmd(base + " --report old.json --json", 1);
  assert.equal(first.revision, 2, first.error);
  assert.equal(JSON.parse(first.output).runtime[0].median_ns_per_op, 1000);
  const artifact = await cmd("bench a.watt --root . --emit-wasm -o cases.wasm", 2);
  assert.equal(artifact.download.path, "pkg/cases.wasm");
  const check = "bench --recheck old.json --max-ns ";
  const replay = await cmd(check + "1001 --report replay.json --json", 3);
  assert.equal(replay.revision, 4, replay.error);
  assert.match(replay.output, /"seed":18446744073709551615/);
  assert.equal(replay.output.match(/"checksum":-?\d+/)[0], first.output.match(/"checksum":-?\d+/)[0]);
  assert.deepEqual(JSON.parse(replay.output).changes, [{
    kind: "THRESHOLD_CHANGED", old_max_ns: null, new_max_ns: 1001, old_passed: true, new_passed: true,
  }]);
  const before = await snapshot(env.DB, owner);
  assert.equal((await cmd(check + "1000 --report replay.json")).passed, false);
  assert.match((await cmd(base + " --baseline old.json")).output, /ENVIRONMENT_CHANGED_OR_UNKNOWN/);
  const changed = await cmd("bench a.watt --baseline old.json --json");
  assert.equal(JSON.parse(changed.output).comparisons[0].reason, "WORKLOAD_CHANGED");
  const same = await cmd("bench a.watt --baseline old.json --baseline-target a.watt --json");
  assert.deepEqual(JSON.parse(same.output).comparisons.map(c => c.reason),
    ["ENVIRONMENT_CHANGED_OR_UNKNOWN", "ENVIRONMENT_CHANGED_OR_UNKNOWN"]);
  const diff = await cmd("bench b.watt --baseline old.json --baseline-target a.watt --json");
  assert.deepEqual(JSON.parse(diff.output).comparisons.map(c => c.reason), ["CROSS_RUN_FAILED", "CROSS_RUN_FAILED"]);
  for (const raw of [
    "bench a.watt --baseline old.json --baseline-target b.watt",
    "bench --recheck old.json --max-ns 1 --report ./old.json",
    "bench a.watt --baseline old.json --report ../pkg/old.json",
    "bench --recheck old.json --max-ns 1001 --samples 3",
    "bench a.watt --baseline-target a.watt",
    "bench a.watt --root missing",
    "bench ../other/c.watt --root .",
    "bench cases.wasm --root . --emit-wasm -o output.wasm",
    "bench a.watt --baseline absent.json",
  ]) assert((await cmd(raw)).error, raw);
  assert.deepEqual(await snapshot(env.DB, owner), before);

  const inspect = (text, limit = "1100") => benchmark(modules, { artifacts: { "old.json": encode(new TextEncoder().encode(text)) } },
    ["bench", "", "", "", "", "1000", "7", "42", limit, "json", "", "", "", "old.json", ""],
    x => x, () => { throw Error("Recheck must never load a module."); });
  const large = first.output.replace('"samples_ns_per_op":[1000', '"samples_ns_per_op":[9007199254740992');
  assert.notEqual(large, first.output);
  assert.equal((await inspect(large, "9007199254740992")).passed, false);
  assert.equal((await inspect(large, "9007199254740993")).passed, true);
  for (const [pattern, replacement] of [
    [/"seed":\d+/, '"seed":-1'], [/"seed":\d+/, '"seed":"42"'],
    [/"samples":3/, '"samples":0'], [/"iterations":1000/, '"iterations":999'],
    [/"result":1764/, '"result":1'], [/"samples_ns_per_op":\[1000/, '"samples_ns_per_op":[0'],
  ]) await assert.rejects(inspect(first.output.replace(pattern, replacement)), /Invalid|out of range/);
  const measured = await inspect(first.output.replace('"median_ns_per_op":1000', '"median_ns_per_op":30'));
  assert.equal(JSON.parse(measured.output).runtime[0].median_ns_per_op, 1000);
});

test("one compilation produces a reusable suite, matching binary and report", async () => {
  const owner = "paired";
  const cmd = (raw, revision) =>
    post({ action: "shell", raw, revision }, owner);
  const test = "test main.watt app.wasm cases.wasm report.json";
  const { calls } = dispatch(modules, null, ["watt.wasm"], test + "\n");
  assert.deepEqual(calls, [
    [
      0,
      [
        "compiler.wasm",
        "test",
        "--emit-wasm",
        "main.watt",
        "-o",
        "cases.wasm",
        "--module",
        "app.wasm",
        "--report",
        "report.json",
      ],
    ],
    [
      2,
      ["cases.wasm", "app.wasm", "", "cover", "main.watt", "-o", "cov0.wasm"],
    ],
  ]);
  assert.equal((await cmd(test, 0)).revision, 1);
  const suite = await cmd(
    "test -o reuse.wasm main.watt --report check.json --emit-wasm",
    1,
  );
  assert.equal(suite.download.path, "reuse.wasm");
  const { artifacts } = await post({ action: "workspace" }, owner);
  assert.equal(suite.download.wasm, artifacts["cases.wasm"]);
  assert.equal(artifacts["report.json"], artifacts["check.json"]);
  const report = JSON.parse((await cmd("cat report.json", 2)).output);
  for (const [file, hash] of [
    ["cases.wasm", report.suite_sha256],
    ["app.wasm", report.implementation_sha256],
  ]) {
    const bytes = Buffer.from(artifacts[file], "base64");
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    assert.equal(Buffer.from(digest).toString("hex"), hash);
  }
  assert.match(
    (await cmd("test reuse.wasm --target app.wasm", 2)).output,
    /PASS test_square/,
  );
  for (const raw of [
    "test --emit-wasm main.watt -o cases.wasm -o extra.wasm",
    "test --emit-wasm main.watt -o cases.wasm --report app.wasm",
    "test main.watt app.wasm ./app.wasm",
    "test main.watt app.wasm cases.wasm --report one.json --report two.json",
    "test main.watt --target app.wasm --emit-wasm",
  ])
    assert((await cmd(raw, 2)).error, raw);
  const unchanged = await post({ action: "workspace" }, owner);
  assert.equal(unchanged.revision, 2);
  assert.deepEqual(unchanged.artifacts, artifacts);
});

test("shared WATT CLI builds and tests programs, preserving disk artifacts across requests", async () => {
  const user = "cli-vm";
  let revision = 0;
  const cmd = async (raw, options = {}) => {
    const data = await post(
      { action: "shell", raw, revision, ...options },
      user,
    );
    if (data.revision !== undefined) revision = data.revision;
    return data;
  };
  assert.equal(
    (await cmd("watt run main.watt --invoke square 9")).output,
    "81",
  );
  assert.equal((await cmd("run")).output, "144");
  assert.equal(
    (await cmd("run", { current: "add.watt", dirty: true })).save,
    true,
  );
  assert.match((await cmd("check main.watt")).output, /OK/);
  assert.match(
    (await cmd("test", { current: "add.watt" })).output,
    /PASS test_add/,
  );
  assert.equal(revision, 0);
  assert.equal((await cmd("ls")).output, "add.watt\nmain.watt\n");
  assert.equal((await cmd("pwd")).output, "/home");
  assert.equal((await cmd("mkdir nested")).revision, 1);
  assert.equal((await cmd("cd nested")).cwd, "nested");
  assert.equal((await cmd("cd", { cwd: "nested" })).cwd, "");
  assert((await cmd("rmdir .", { cwd: "nested" })).error);
  assert((await cmd("cp main.watt other.watt", { dirty: true })).error);
  assert.equal(
    (await cmd("cp main.watt nested/example.watt")).open,
    "nested/example.watt",
  );
  assert.equal(revision, 2);
  assert.equal((await cmd("ls nested")).output, "example.watt\n");
  assert.match(
    (await cmd("cat example.watt", { cwd: "nested" })).output,
    /square/,
  );
  assert((await cmd("cp main.watt nested/example.watt")).error);
  const compiled = await cmd("build example.watt -o app.wasm", {
    cwd: "nested",
  });
  assert.equal(compiled.download.path, "nested/app.wasm");
  assert.equal((await cmd("run nested/app.wasm")).output, "144");
  assert.equal((await cmd("run nested/app.wasm square 5")).output, "25");
  const tests = await cmd("test main.watt prog.wasm suite.wasm report.json");
  assert.match(tests.output, /PASS test_square/);
  assert(!tests.download);
  assert.match((await cmd("cat report.json")).output, /test_square/);
  assert.match((await cmd("check suite.wasm nested/app.wasm")).output, /PASS/);
  assert.match((await cmd("ls")).output, /suite.wasm/);
  assert.equal((await cmd("build add.watt")).download.path, "out.wasm");
  assert.equal((await cmd("check suite.wasm out.wasm")).passed, false);
  assert.equal((await cmd("run out.wasm add 2 3")).output, "5");
  for (const raw of [
    "build main.watt -o",
    "build main.watt -o --json",
    "build main.watt --typo.wasm",
    "profile nested/app.wasm --report --typo.json",
    "profile nested/app.wasm --pprof --typo.pb",
  ]) {
    // Reject in the shared CLI before the worker checks path extensions.
    assert.match((await cmd(raw)).error, /usage/i, raw);
  }
  for (const raw of [
    "run missing.wasm",
    "build main.watt main.watt",
    "test main.watt a.wasm b.wasm main.watt",
    "test main.watt x.wasm ./x.wasm",
    "cd bad\nls",
    "cat ../outside",
  ]) {
    assert((await cmd(raw)).error, raw);
  }
  assert((await cmd("run", { revision: 0 })).error);
  assert((await cmd("ls", { cwd: "missing" })).error);
  assert.equal(revision, 5);
  assert(
    (
      await post(
        { action: "shell", raw: "run prog.wasm", revision: 0 },
        "different",
      )
    ).error,
  );
  assert(
    (await post({ action: "mkdir", revision, path: "prog.wasm" }, user)).error,
  );
  assert(
    (
      await post(
        {
          action: "write_source",
          revision,
          path: "prog.wasm/main.watt",
          source: "x",
        },
        user,
      )
    ).error,
  );
  assert(
    (await post({ action: "rmdir", revision, path: "nested" }, user)).error,
  );
  const workspace = await post({ action: "workspace" }, user);
  assert.equal(workspace.artifacts["nested/app.wasm"], compiled.download.wasm);
  assert(
    (
      await post(
        { action: "delete_source", revision: 0, path: "out.wasm" },
        user,
      )
    ).error,
  );
  assert.equal(
    (await post({ action: "delete_source", revision, path: "out.wasm" }, user))
      .revision,
    6,
  );
  assert(
    !Object.hasOwn(
      (await post({ action: "workspace" }, user)).artifacts,
      "out.wasm",
    ),
  );
});

test("WATT explains only the saved selection with no implicit model call or draft", async () => {
  const user = "excerpts";
  const path = "src/demo.watt";
  const local = (action, params) => post({ action, ...params }, user);
  const source = "private\n(func $bad\nλ\r\n\t\n";
  await local("write_source", { path, source, revision: 0 });
  const before = await local("workspace");
  assert.equal(before.revision, 1);
  const raw = "watt explain --lines=2 --question 'Why?' --json";
  const command = await local("shell", { raw, current: path, revision: 1 });
  assert.deepEqual(command.intent, ["explain", "/home/" + path, "2", "Why?", "json", ""]);
  const opts = agentArgs("explain", command.intent.slice(1), (file) => file.slice(6), "");
  assert.equal(opts.path, path);
  assert((await local("explain", { ...opts, revision: 1 })).error);
  const sent = [];
  const send = async (prompt) => {
    sent.push(prompt);
    return "Incomplete declaration.";
  };
  const explain = (params) =>
    author(env.DB, user, { action: "explain", revision: 1, ...opts, ...params }, modules, send);
  const report = await explain();
  assert.deepEqual(JSON.parse(report.output), {
    path, revision: "1", lines: "2-2", explanation: "Incomplete declaration.",
  });
  assert(!report.source);
  assert.equal(sent.length, 1);
  assert(!sent[0].includes("private") && !sent[0].includes("λ"));
  assert.deepEqual(JSON.parse(sent[0].slice(sent[0].indexOf("{"))), {
    question: "Why?", first: 2, snippet: "(func $bad",
  });
  await explain({ lines: "2-3", question: "Mitä?\nNext" });
  assert.deepEqual(JSON.parse(sent[1].slice(sent[1].indexOf("{"))), {
    question: "Mitä?\nNext", first: 2, snippet: "(func $bad\nλ\r",
  });
  for (const lines of ["", "2\0-3", "01", "0", "1-", "4", "2-6", 2, null])
    await assert.rejects(explain({ lines }));
  for (const params of [{ revision: 0 }, { use: ["add.watt"] }, { suite: "main.watt" }, { question: "\\".repeat(4100) }])
    await assert.rejects(explain(params));
  assert.equal(sent.length, 2);
  assert.deepEqual(await local("workspace"), before);
});

test("WATT previews pin libraries, compile only named inputs and fail before sending invalid requests", async () => {
  const owner = "author-index";
  const { files } = await snapshot(env.DB, owner);
  const pin = await digest(files["add.watt"]);
  const sent = [];
  const preview = (options, reply = files["main.watt"]) =>
    author(env.DB, owner, {
      action: "generate", revision: 0, path: "sum.watt", question: "Add λ", ...options,
    }, modules, async (text) => { sent.push(text); return reply; });
  for (const options of [
    { use: ["add.watt@bad"] }, { use: ["add.watt@"] }, { use: [42] },
    { use: ["add.watt", "add.watt"] }, { use: ["other.watt"] },
    { path: "bad.txt" }, { suite: "bad.watt" }, { question: "  " }, { question: "a".repeat(9000) },
  ]) await assert.rejects(preview(options));
  assert.equal(sent.length, 0);
  await preview({ use: ["add.watt@" + pin] });
  const task = JSON.parse(sent[0].slice(sent[0].indexOf("{")));
  assert.equal(task.task, "Add λ");
  assert.deepEqual(task.entries.map((entry) => entry.sha256), [pin]);
  assert(!sent[0].includes("Square an integer"));
  const linked = '(module (import-source "add.watt" "add" (func $a (param i32 i32) (result i32))) (func (export "f") (result i32) (test (args) (expect 3)) i32.const 1 i32.const 2 call $a))';
  await assert.rejects(preview({}, linked));
  assert.match((await preview({ use: ["add.watt"] }, linked)).output, /PASS/);
  assert.equal((await snapshot(env.DB, owner)).revision, 0);
});

test("every WATT turn up to 32 binds the model, seals success and stops at the limit", async () => {
  const identity = "a".repeat(64);
  const prompt = "Keep sum λ";
  const key = await digest(prompt + identity);
  const step = (operation, state, provider = identity) =>
    executeWasi(modules.source,
      ["source.wasm", "turn", "prompt", provider, "32", operation],
      { prompt, state, reply: "(broken)" }, "",
    ).output.split("\n");
  let [state, request] = step("start", "");
  assert.equal(request, prompt);
  for (let attempts = 1; attempts <= 32; attempts++) {
    assert.deepEqual(JSON.parse(state), { key, attempts });
    assert.throws(() => step("resume", state, "b".repeat(64)), /STALE_SESSION/);
    const [finished, none] = step("pass", state);
    assert.deepEqual(JSON.parse(finished), { key, attempts, passed: true });
    assert.equal(none, "");
    assert.throws(() => step("resume", finished), /STALE_SESSION/);
    const [saved, resumed] = step("resume", state);
    const [next, retry] = step("retry", state);
    assert.equal(saved, next);
    assert(!resumed.includes("(broken)"));
    assert.equal(retry.includes("(broken)"), attempts < 32);
    if (attempts === 32) {
      assert.equal(next, state);
      assert.equal(retry, "");
      assert.equal(resumed, "");
    }
    state = next;
  }
});

test("WATT retries only rejected drafts and resumes only the exact pending request", async () => {
  const owner = "iterations", session = "work.json";
  const initial = await snapshot(env.DB, owner);
  const good = initial.files["main.watt"];
  const bad = good.replace("i32.mul", "i32.add");
  const calls = [];
  const run = (options = {}, reply = good, model = "example") =>
    author(env.DB, owner, {
      revision: 0, action: "optimize", path: "main.watt", ...options,
    }, modules, async (prompt) => {
      calls.push(prompt);
      return typeof reply === "function" ? reply() : reply;
    }, model);
  // A full first prompt must not be truncated to make room for a retry.
  let sent = 0;
  await assert.rejects(author(env.DB, owner, {
    action: "generate", path: "sum.watt", revision: 0, iterations: 2, question: "x".repeat(7800),
  }, modules, async () => { sent++; return "(broken)"; }), /8 KiB/);
  assert.equal(sent, 1);
  const resumed = { revision: 1, session, resume: true, iterations: 2 };
  for (const options of [{iterations: 0}, {iterations: 33}, {iterations: "2"}, {resume: true},
    {session: "main.watt"}, {session: "no/progress.json"}, {session, resume: true}])
    await assert.rejects(run(options));
  assert.equal(calls.length, 0);
  await assert.rejects(run({session}, bad), /rejected by tests/);
  const first = await snapshot(env.DB, owner);
  assert.deepEqual(first.files, initial.files);
  const checkpoint = JSON.parse(atob(first.artifacts[session]));
  assert.equal(checkpoint.attempts, 1);
  assert.deepEqual(Object.keys(checkpoint), ["key", "attempts"]);
  assert.equal(first.revision, 1);
  await assert.rejects(run({...resumed, resume:false}), /new session/);
  await assert.rejects(run({...resumed, iterations:1}), /BUDGET_EXHAUSTED/);
  await assert.rejects(run({...resumed, question:"Other task"}), /STALE_SESSION/);
  await assert.rejects(run(resumed, good, "other-model"), /STALE_SESSION/);
  assert.equal(calls.length, 1);
  const preview = await run(resumed);
  assert.match(calls[1], /previous attempt/);
  assert(!calls[1].includes(checkpoint.key));
  assert.equal(preview.attempts, 2);
  assert.equal(preview.revision, 3);
  assert.equal(preview.source, good);
  await assert.rejects(run({...resumed, iterations:3, revision:3}), /STALE_SESSION/);
  const after = await snapshot(env.DB, owner);
  assert(JSON.parse(atob(after.artifacts[session])).passed);
  assert.deepEqual(after.files, initial.files);
  assert.deepEqual((await snapshot(env.DB, "other-account")).artifacts, undefined);
  const retry = await run({revision:3, iterations:3}, () => calls.length === 3 ? bad : good);
  assert.equal(retry.attempts, 2);
  assert.match(calls[3], /Previous candidate .*i32.add/);
  assert.deepEqual(await snapshot(env.DB, owner), after);
  await assert.rejects(run({revision:3, iterations:3, session:"interrupt.json"}, () => {
    throw Error("Provider interrupted");
  }), /interrupted/);
  assert.equal(calls.length,5);
  assert.equal((await snapshot(env.DB, owner)).revision,4);
  await assert.rejects(run({revision:4, iterations:2, session:"race.json"}, async () => {
    await post({action:"write_source", revision:5, path:"main.watt",source:"(module)"},owner);
    return bad;
  }), /Disk changed/);
  assert.equal(calls.length,6);
  assert.equal((await snapshot(env.DB,owner)).files["main.watt"],"(module)");
});

test("each Studio retry checks the credential and consumes its own quota", async (t) => {
  t.mock.method(Date, "now", () => 120100);
  const user = "turn-reserve", original = globalThis.fetch;
  const act = (action, params = {}) => post({ action, revision:0, ...params }, user);
  await act("configure", {key:"sk-"+"synthetic-".repeat(4),accepted:true});
  const args = {path:"main.watt",iterations:5};
  let calls = 0;
  try {
    globalThis.fetch = async () => {
      calls++;
      if (calls === 4) await act("forget");
      return Response.json({status:"completed",output:[
        {type:"message",role:"assistant",content:[{type:"output_text",text:"(broken)"}]},
      ]});
    };
    assert.match((await act("optimize",args)).error,/AI command limit/);
    assert.equal(calls,3);
    db.exec("DELETE FROM limits");
    assert.match((await act("optimize",args)).error,/Settings changed/);
    assert.equal(calls,4);
  } finally {
    globalThis.fetch = original;
  }
});

test("profile agents explain unfinished excerpts, test drafts, preserve files and withhold settings from MCP", async () => {
  const user = "author",
    key = "sk-" + "synthetic-".repeat(4);
  const act = (action, params = {}) =>
    post({ action, revision: 1, ...params }, user);
  const path = "broken.watt";
  await post(
    {
      action: "write_source",
      path,
      source: "private first line\n(func missing\nprivate last line",
      revision: 0,
    },
    user,
  );
  assert((await act("explain", { path })).error);
  await act("configure", { key, accepted: true });
  const before = await act("workspace");
  const original = globalThis.fetch;
  const prompts = [];
  let reply = "An unfinished declaration.";
  try {
    globalThis.fetch = async (url, opts) => {
      assert.equal(url, "https://api.openai.com/v1/responses");
      assert.equal(opts.headers.Authorization, "Bearer " + key);
      const body = JSON.parse(opts.body);
      assert.equal(body.model, "gpt-6.2-sol");
      prompts.push(body.input);
      return Response.json({
        status: "completed",
        output: [
          {
            type: "message",
            role: "assistant",
            content: [{ type: "output_text", text: reply }],
          },
        ],
      });
    };
    assert.equal(
      (await act("explain", { path, lines: "2-2", question: "What?" })).output,
      reply,
    );
    assert(
      prompts[0].includes("(func missing") && !prompts[0].includes("private"),
    );
    reply = before.files["main.watt"];
    const draft = await act("generate", {
      question: "Write a square function",
      path: "new.watt",
      use: ["add.watt"],
      suite: "main.watt",
    });
    assert.match(draft.output, /PASS/);
    assert(
      prompts[1].includes("add.watt") && !prompts[1].includes("private first"),
    );
    const optimized = await act("optimize", { path: "main.watt" });
    assert.match(optimized.output, /→/);
    assert.deepEqual(await act("workspace"), before);
    assert((await act("explain", { path })).error);
  } finally {
    globalThis.fetch = original;
  }
  const direct = (action, params, reply) =>
    author(
      env.DB,
      user,
      { action, revision: 1, ...params },
      modules,
      async () => reply,
    );
  await assert.rejects(direct("explain", { path, lines: "4-3" }), /FIRST-LAST/);
  await assert.rejects(
    direct("generate", { path, question: "replace" }),
    /new output/,
  );
  await assert.rejects(
    direct(
      "optimize",
      { path: "main.watt" },
      before.files["main.watt"].replace("i32.mul", "i32.add"),
    ),
    /rejected by tests/,
  );
  const gen = await direct(
    "generate",
    { path: "new.watt", question: "generate" },
    "```watt\n" + before.files["main.watt"] + "```",
  );
  assert.match(gen.source, /^\(module/);
  for (const name of [
    "install",
    "explain",
    "generate",
    "optimize",
    "select_model",
    "models",
  ])
    assert((await rpc("tools/call", { name, arguments: {} }, user)).error);
});

test("Studio shell shows and suppresses SIMD interleave advice without changing the disk", async () => {
  const owner = "simd-interleave";
  const source = read("tests/interleave/lint.wat", "utf8");
  const ignored = source.replace("(local.set $x", ";; @lint-ignore SIMD_INTERLEAVE: measured slower\n    (local.set $x");
  const entries = [["lint.wat", source], ["ignored.wat", ignored]];
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const before = await snapshot(env.DB, owner);
  const lint = async raw => {
    const reply = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.equal(reply.passed, true, reply.error);
    assert.equal(reply.revision, 1);
    assert.deepEqual(await snapshot(env.DB, owner), before);
    return reply.output;
  };
  const message = "Possible independent SIMD chains. Try --interleave=auto and compare with --interleave=off.";
  for (const [file, text] of entries) {
    const report = JSON.parse(await lint(`lint ${file} --json --strict`));
    assert.deepEqual(JSON.parse(await lint(`lint ${file} --simd-hints --json --strict`)), report);
    assert.equal(report.file, file);
    assert.equal(report.revision, await digest(text));
    assert.deepEqual(report.diagnostics, []);
    assert.ok(!Object.hasOwn(report, "omitted"));
    if (file === "lint.wat") {
      assert.deepEqual(report.hints, [{
        code: "SIMD_INTERLEAVE", file, op: "local.set", lanes: 3, message,
        span: { line: 6, column: 5, start: 164, end: 969 },
      }]);
      assert.ok(!Object.hasOwn(report, "lint_ignores"));
    } else {
      assert.deepEqual(report.hints, []);
      assert.deepEqual(report.lint_ignores, [{
        code: "SIMD_INTERLEAVE", file, reason: "measured slower", status: "suppressed",
        span: { line: 6, column: 5, start: 164, end: 212 },
        target: { line: 7, column: 5, start: 217, end: 1022 },
      }]);
    }
  }
  assert.equal(await lint("lint lint.wat"), `lint.wat:6:5 SIMD_INTERLEAVE ${message} [164,969)\n`);
});

test("SIMD suggestions retain checked file positions and leave strict lint read-only", async () => {
  const owner = "simd-advice";
  const source = read("tests/simd-reads.wat.txt", "utf8");
  const path = "reads.wat";
  const result = await post({ action: "write_source", path, revision: 0, source }, owner);
  assert.equal(result.revision, 1);
  const before = await snapshot(env.DB, owner);
  const lint = async flags => {
    const raw = `lint ${path} --strict --json ${flags}`;
    const response = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.ok(response.output, response.error);
    return JSON.parse(response.output);
  };
  const ordinary = await lint("");
  const { hints, ...same } = await lint("--simd-hints");
  assert.ok(!Object.hasOwn(ordinary, "hints"));
  assert.deepEqual(same, ordinary);
  const bytes = Buffer.from(source);
  assert.equal(hints.length, 1);
  assert.equal(hints[0].code, "SIMD_I32_LOAD_QUAD");
  assert.equal(hints[0].op, "i32.load");
  assert.equal(hints[0].lanes, 4);
  assert.deepEqual(hints[0].span, {
    line: 5, column: 13,
    start: bytes.indexOf("(local.set $a"),
    end: bytes.indexOf("\n    local.get $a"),
  });
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("SIMD write advice excludes even a single byte outside the initial memory", async () => {
  const owner = "simd-writes";
  const source = read("tests/simd-writes.wat.txt", "utf8");
  const entries = [["fits.wat", source], ["partial.wat", source.replaceAll("65520", "65521")]];
  const narrow = width => {
    const body = Array.from({ length: 16 / width }, (_, i) =>
      `(i32.store${8 * width} offset=${width * i} (i32.const 65520) (local.get $v))`);
    return `(func (param $v i32)\n${body.join("\n")})`;
  };
  const groups = `(module (memory 1)\n${narrow(1)}\n${narrow(2)})`;
  entries.push(["narrow.wat", groups], ["tail.wat", groups.replaceAll("65520", "65521")]);
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const before = await snapshot(env.DB, owner);
  const codes = async file => {
    const raw = `lint ${file} --strict --simd-hints --json`;
    const reply = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.ok(reply.output, reply.error);
    return JSON.parse(reply.output).hints.map(item => item.code);
  };
  assert.deepEqual(await codes("fits.wat"), ["SIMD_I32_STORE_QUAD"]);
  assert.deepEqual(await codes("partial.wat"), []);
  assert.deepEqual(await codes("narrow.wat"), ["SIMD_I8_STORE_GROUP", "SIMD_I16_STORE_GROUP"]);
  assert.deepEqual(await codes("tail.wat"), []);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("SIMD lane advice keeps types and resets between Studio shell commands", async () => {
  const owner = "simd-lane-advice";
  const path = "lane-groups.wat";
  const dependent = "dependent-lanes.wat";
  const source = read("tests/simd-lanes.wat.txt", "utf8");
  const entries = [[path, source], [dependent, source.replaceAll("(local.get $two)", "(local.get $first)")]];
  const store = "(i32.store (local.get $p) (i32.add (i32.load (local.get $p)) (i32.const 5)))";
  const array = `(module (memory 1) ;; 8 × i32
  (func (local $p i32)
    (local.set $p (i32.const 4))
    (loop
      ${store}
      (local.set $p (i32.add (local.get $p) (i32.const 4)))
      (br_if 0 (i32.lt_u (local.get $p) (i32.const 36))))))`.replaceAll("\n", "\r\n");
  entries.push(["array.wat", array], ["tail.wat", array.replace("(i32.const 36)", "(i32.const 32)")],
    ["conditional.wat", array.replace(store, `(if (i32.load8_u (local.get $p)) (then ${store}))`)]);
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const before = await snapshot(env.DB, owner);
  const lint = async (file, flags) => {
    const raw = `lint ${file} --strict ${flags}`;
    const reply = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.equal(reply.passed, true, reply.error);
    assert.ok(reply.output, reply.error);
    return reply.output;
  };

  const { hints, ...ordinary } = JSON.parse(await lint(path, "--simd-hints --json"));
  assert.deepEqual(hints.map(hint => [hint.code, hint.op, hint.lanes]), [
    ["SIMD_I64_PAIR", "i64.add", 2],
    ["SIMD_F32_QUAD", "f32.add", 4],
    ["SIMD_F64_PAIR", "f64.add", 2],
  ]);
  assert.deepEqual(JSON.parse(await lint(path, "--json")), ordinary);
  assert.deepEqual(JSON.parse(await lint(dependent, "--simd-hints --json")).hints, []);
  const lines = hints.map(({ span, code, message }) => `${path}:${span.line}:${span.column} ${code} ${message} [${span.start},${span.end})`);
  assert.equal((await lint(path, "--simd-hints")).trimEnd(), lines.join("\n"));
  const { hints: loops, ...plain } = JSON.parse(await lint("array.wat", "--simd-hints --json"));
  assert.deepEqual(JSON.parse(await lint("array.wat", "--json")), plain);
  assert.deepEqual(loops.map(h => [h.code, h.op, h.lanes]), [["SIMD_I32_ARRAY_ADD", "i32.add", 4]]);
  for (const op of ["v128.load", "i32x4.add", "v128.store"]) assert.ok(loops[0].message.includes(op));
  const bytes = Buffer.from(array);
  assert.deepEqual(loops[0].span, { line: 4, column: 5, start: bytes.indexOf("(loop"), end: bytes.length - 2 });
  for (const file of ["tail.wat", "conditional.wat"]) {
    assert.deepEqual(JSON.parse(await lint(file, "--simd-hints --json")).hints, []);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("source-only review needs no implementation or publication", async () => {
  const user = "unlinked";
  const source = '(module\n  ;; TODO Finish integration\n  (func (export "probe") (result i32) call $missing))\n';
  const cmd = raw => post({ action: "shell", raw, revision: 1 }, user);
  assert.equal((await post({ action: "write_source", path: "unit.watt", revision: 0, source }, user)).revision, 1);
  assert.match((await cmd("lint unit.watt --style --source-only")).output, /NO_INLINE_TEST/);
  assert.match((await cmd("lint --source-only unit.watt --strict --style")).error, /NO_INLINE_TEST/);
  assert.match((await cmd("doc unit.watt --format tasks --source-only")).output, /TODO Finish integration/);
  for (const raw of ["lint unit.watt --style", "lint unit.watt --source-only", "doc --source-only unit.watt", "check unit.watt"])
    assert((await cmd(raw)).error, raw);
  const after = await post({ action: "workspace" }, user);
  assert.equal(after.revision, 1);
  assert.equal(after.files["unit.watt"], source);
});

test("WATT source tools preview and validate edits before publishing", async () => {
  const user = "cli-source";
  const path = "src/demo.watt";
  const source = '(module\n(func (export "f") (result i32) i32.const 5))\n';
  const save = (source, revision) =>
    post({ action: "write_source", path, source, revision }, user);
  const cmd = (raw, revision = 1) =>
    post({ action: "shell", raw, revision, cwd: "src" }, user);
  assert.equal((await save(source, 0)).revision, 1);
  const preview = await cmd("watt fmt demo.watt");
  assert.equal(preview.output, source.replace("\n(", "\n  ("));
  assert.match((await cmd("fmt demo.watt --check")).error, /would change/);
  const warnings = await cmd("lint demo.watt --style");
  assert.match(warnings.output, /MISSING_DOC/);
  assert.match(warnings.output, /NO_INLINE_TEST/);
  assert.match(
    (await cmd("lint demo.watt --style --strict")).error,
    /MISSING_DOC/,
  );
  assert((await cmd("exec source.wasm fmt demo.watt --write")).error);
  assert.equal((await post({ action: "workspace" }, user)).files[path], source);
  assert.equal((await cmd("fmt demo.watt --write")).revision, 2);
  assert.equal(
    (await post({ action: "workspace" }, user)).files[path],
    preview.output,
  );
  assert.equal((await cmd("fmt demo.watt --check", 2)).passed, true);
  assert.equal((await save("(module\n(func bad.op))", 2)).revision, 3);
  assert((await cmd("fmt demo.watt --write", 3)).error);
  assert.equal((await post({ action: "workspace" }, user)).revision, 3);
});

test("WATT lint bounds its local table and syntax index independently of the compiler", () => {
  // Exercise the standalone guest directly beyond the compiler and editor limits.
  const scan = (source) =>
    executeWasi(
      modules.source,
      ["source.wasm", "lint", "example.watt"],
      { "example.watt": source },
      "",
      null,
      { outputs: [] },
    ).output;
  const locals = (n) => "(module (func (local " + "i32 ".repeat(n) + ")))";
  const records = (n) => "(module " + "a ".repeat(n - 2) + ")";
  assert.equal(scan(locals(32768)), "");
  assert.throws(() => scan(locals(32769)), /capacity exceeded/);
  assert.equal(scan(records(196608)), "");
  assert.throws(() => scan(records(196609)), /capacity exceeded/);
});

test("guest lint resolves local references and reports only the unused name in the current file", async () => {
  const owner = "lint-local";
  const current = "src/locals.watt";
  const source = `(module
  (type $T (func (param i32 i32)))
  (func (type $T) (local i32 i32)
    (local $Aa i32) (local $B@ i32)
    local.get 0x0_4 drop
    (drop (local.tee $B@ (i32.const 5))))
  (func (; λ🎵 ;) (local $Aa i32)
    ;; local.get $Aa
    nop))
`;
  const cmd = (raw) =>
    post({ action: "shell", raw, current, revision: 1 }, owner);
  assert.equal(
    (
      await post(
        { action: "write_source", path: current, source, revision: 0 },
        owner,
      )
    ).revision,
    1,
  );
  const expected = "src/locals.watt:7:25 UNUSED_LOCAL Unused local $Aa";
  assert.equal((await cmd("lint")).output, expected + "\n");
  assert.equal((await cmd("lint --strict")).error, expected);
  assert.equal((await cmd("lint --strict src/locals.watt")).error, expected);
  assert.match(
    (await cmd("lint --style src/locals.watt --strict")).error,
    /UNUSED_LOCAL/,
  );
  assert((await cmd("lint src/locals.watt main.watt")).error);
  assert((await cmd("fmt --write --check")).error);
  assert.equal((await cmd("fmt --check")).passed, true);
  const disk = await post({ action: "workspace" }, owner);
  assert.equal(disk.files[current], source);
  assert.equal(disk.revision, 1);
});

test("guest doc and lint bind comments to the current source without saving changes", async () => {
  const owner = "guest-doc";
  const current = "src/doc.watt";
  const source = read("tests/doc-comments.txt", "utf8");
  const cmd = (raw) =>
    post({ action: "shell", raw, current, revision: 1, cwd: "src" }, owner);
  const saved = await post(
    { action: "write_source", path: current, source, revision: 0 },
    owner,
  );
  assert.equal(saved.revision, 1);
  const markdown = (await cmd("doc")).output;
  assert.match(markdown, /Title &amp; &lt;example>/);
  assert(markdown.includes("**param slot/0** First slot"));
  assert(!markdown.includes("hidden"));
  assert.equal(
    (await cmd("watt doc --format markdown doc.watt")).output,
    markdown,
  );
  const warnings = [
    "src/doc.watt:4:21 UNKNOWN_DOC_PARAM $foo has no parameter named z",
    "src/doc.watt:16:19 DOC_PARAM_TYPE Incorrect type for x",
    "src/doc.watt:17:6 DOC_RETURN_TYPE a🍕 returns ()",
  ].join("\n");
  assert(markdown.endsWith(warnings + "\n"));
  const tasks =
    "src/doc.watt:19:6 TODO Check price\nsrc/doc.watt:20:6 FIXME Later\n";
  for (const raw of ["doc --format tasks", "lint doc.watt --format tasks"]) {
    assert.equal((await cmd(raw)).output, tasks + warnings + "\n");
  }
  assert.equal((await cmd("lint --strict")).error, warnings);
  assert((await cmd("doc --format other")).error);
  assert((await cmd("doc --write")).error);
  const workspace = await post({ action: "workspace" }, owner);
  assert.equal(workspace.revision, 1);
  assert.equal(workspace.files[current], source);
});

test("owner-pinned tools self-host, stay isolated across accounts and recover independently", async () => {
  const owner = "tools-alice";
  const other = "tools-bob";
  const folder = "watt/bootstrap";
  const local = (action, params = {}) => post({ action, ...params }, owner);
  const old = (await local("workspace")).files["main.watt"];
  const entries = ["compiler", "shell", "source", "tools", "library"].map(
    (name) => [
      folder + "/" + name + ".watt",
      read("bootstrap/" + name + ".watt", "utf8")
        .replace("WATT shell  /home", "Private CLI /home")
        .replace(
          "invalid or unsupported source near byte",
          "my private compiler at byte",
        ),
    ],
  );
  assert.match(
    (await local("set_toolset", { revision: 0, folder })).error,
    /Missing/,
  );
  assert.equal((await local("install", { revision: 0, entries })).revision, 1);
  const compiler = entries[0][0];
  const cmd = (raw, revision) => local("shell", { raw, revision });
  const first = await cmd("build " + compiler + " -o next.wasm", 1);
  assert.equal(first.revision, 2, first.error);
  const second = await cmd(
    "watt --compiler next.wasm build " + compiler + " -o self.wasm",
    2,
  );
  assert.equal(second.download.wasm, first.download.wasm);
  assert.match(
    (await cmd("--compiler next.wasm test main.watt", 3)).output,
    /PASS test_square/,
  );
  assert.equal(
    (await cmd("--compiler next.wasm run main.watt", 3)).output,
    "144",
  );
  assert.equal(
    (await tool("run", { path: "main.watt", compiler }, owner))
      .structuredContent.output,
    "144",
  );
  assert((await tool("run", { path: "main.watt", compiler }, other)).isError);
  assert(
    (
      await rpc(
        "tools/call",
        { name: "set_toolset", arguments: { revision: 3, folder } },
        owner,
      )
    ).error,
  );
  assert((await local("set_toolset", { revision: 2, folder })).error);
  assert.equal(
    (await local("set_toolset", { revision: 3, folder })).revision,
    4,
  );
  assert.deepEqual((await local("workspace")).toolset, { folder, revision: 3 });
  assert.equal(
    JSON.parse((await cmd("repl :check f64 unreachable", 4)).output).type,
    "f64",
  );
  assert.equal((await cmd("library orgs", 4)).output, "watt  Sendanor\n");
  assert.match((await cmd("help", 4)).output, /Private CLI/);
  assert.match((await cmd("ls", 4)).output, /main.watt/);
  assert.equal((await cmd("fmt main.watt --check", 4)).passed, true);
  assert.match((await cmd("doc main.watt --strict", 4)).output, /## `square`/);
  assert.equal(
    (await cmd("lint --strict " + folder + "/source.watt", 4)).output,
    "",
  );
  assert.match((await cmd("test main.watt", 4)).output, /PASS test_square/);
  assert((await cmd("run main.watt", 4)).passed);
  const broken = await local("write_source", {
    path: compiler,
    source: "(broken)",
    revision: 4,
  });
  assert.equal(broken.revision, 5);
  assert.match(
    (await cmd("check " + compiler, 5)).error,
    /my private compiler/,
  );
  assert((await local("set_toolset", { revision: 5, folder })).error);
  assert.equal(
    (await tool("run", { path: "main.watt" }, owner)).structuredContent.output,
    "144",
  );
  const path = "main.watt";
  assert.equal(
    (
      await tool(
        "write_source",
        { path, source: old.replace("const 12", "const 5"), revision: 0 },
        other,
      )
    ).structuredContent.revision,
    1,
  );
  assert.equal(
    (await tool("run", { path }, other)).structuredContent.output,
    "25",
  );
  assert.equal((await post({ action: "workspace" }, other)).toolset, null);
  const remote = (raw) => post({ action: "shell", raw, revision: 1 }, other);
  assert.match((await remote("help")).output, /WATT shell/);
  assert((await remote("--compiler next.wasm run main.watt")).error);
  assert((await remote("cat " + compiler)).error);
  assert.equal(
    (await local("set_toolset", { folder: null, revision: 5 })).revision,
    6,
  );
  assert.match((await cmd("help", 6)).output, /WATT shell/);
  assert.equal((await local("workspace")).toolset, null);
});

test("modified shell cannot substitute an operation and settings remain reachable", async () => {
  const call = (action, args) => post({ action, ...args }, "tool-guard");
  const folder = "dev";
  const entries = ["compiler", "shell", "source", "tools"].map((name) => [
    folder + "/" + name + ".watt",
    read("bootstrap/" + name + ".watt", "utf8").replace(
      "tools.wasm",
      "other.wasm",
    ),
  ]);
  await call("install", { revision: 0, entries });
  assert.equal(
    (await call("set_toolset", { revision: 1, folder })).revision,
    2,
  );
  assert.match(
    (await call("shell", { raw: "ls", revision: 2 })).error,
    /differ from trusted CLI/,
  );
  assert.equal(
    (await call("shell", { raw: "library orgs", revision: 2 })).output,
    "watt  Sendanor\n",
  );
  assert.equal(
    (await call("set_toolset", { revision: 2, folder: null })).revision,
    3,
  );
});

// WATT-003 Exercise the largest valid requests and late write conflicts with the pinned tools.
test("WATT catalog commands share public bytes and install atomically on just one owner's disk", async () => {
  const cmd = (raw, revision = 0, options = {}, owner = "library-a") =>
    post(
      { action: "shell", raw: "watt library " + raw, revision, ...options },
      owner,
    );
  const files = sources(JSON.parse(modules.catalog));
  assert.equal((await cmd("orgs")).output, "watt  Sendanor\n");
  assert.equal(
    (await cmd("projects watt")).output,
    "watt/bootstrap\nwatt/examples\n",
  );
  assert.equal(
    (await cmd("export")).output,
    read(dir + "/public/library.json", "utf8"),
  );
  for (const [command, query] of [
    ["list", ""],
    ["list", "BOOTSTRAP"],
    ["search", "IMPORT-SOURCE"],
    ["search", "i32.mul"],
  ]) {
    const expected = search(files, query)
      .map(([name]) => name + "\n")
      .join("");
    assert.equal((await cmd(command + " " + query)).output, expected);
  }
  const folder = "watt/examples/link";
  const main = folder + "/src/main.watt";
  assert.equal((await cmd("show " + main)).output, read(main.slice(5), "utf8"));
  assert.match(
    (await cmd("install " + main, 0, { dirty: true })).error,
    /Save edits/,
  );
  assert.match((await cmd("install " + main + " --disk other")).error, /usage/);
  assert.match((await cmd("install watt/examples/lin")).error, /unknown/);
  assert.equal((await cmd("install " + main)).revision, 1);
  assert.match((await cmd("install " + folder, 1)).error, /Already exists/);
  const after = await post({ action: "workspace" }, "library-a");
  assert.equal(after.revision, 1);
  assert(!after.files[folder + "/lib/math.watt"]);
  const whole = await cmd(
    "install " + folder + "/ --disk /home",
    0,
    {},
    "library-b",
  );
  assert.equal(whole.revision, 1);
  assert.equal(whole.open, main);
  assert.equal(whole.cwd, folder + "/src");
  assert.equal(
    (
      await post(
        { action: "shell", raw: "run main.watt", revision: 1, cwd: whole.cwd },
        "library-b",
      )
    ).output,
    "8",
  );
  assert.equal(
    (await cmd("install watt/bootstrap", 1, { cwd: folder + "/src" })).revision,
    2,
  );
  assert(
    !(await post({ action: "workspace" }, "library-b")).files[
      "watt/bootstrap/library.watt"
    ],
  );
});

test("only the bundled catalog has a separate 4 MiB input allowance", async () => {
  const { libraryCommand } = await import("./site/worker/toolset.mjs");
  const limit = 4 << 20;
  const pinned = { library: encode(read(dir + "/worker/library.wasm")) };
  const run = (catalog) => libraryCommand({ ...modules, catalog }, pinned, ["library.wasm", "export"]);
  const pack = (text) => JSON.stringify([{ id: "a", owner: "π", projects: [{ id: "p", files: [["f", text]] }] }]);
  const large = pack("x".repeat(1 << 20));
  assert.equal(run(large).output, large + "\n");
  const full = pack("x".repeat(limit - Buffer.byteLength(pack(""))));
  assert.equal(Buffer.byteLength(full), limit);
  assert.equal(run(full).output, full + "\n");
  assert.equal(libraryCommand({ ...modules, catalog: full }, null, ["library.wasm", "export"]).output, full + "\n");
  const project = (padding) => JSON.stringify([{ id: "a", owner: "π", projects: [
    { id: "p", files: [["f", "päivä"], ["large", padding]] },
  ] }]);
  const catalog = project("x".repeat(limit - Buffer.byteLength(project(""))));
  assert.equal(Buffer.byteLength(catalog), limit);
  for (const snapshot of [null, pinned]) {
    const installed = libraryCommand({ ...modules, catalog }, snapshot, ["library.wasm", "install", "a/p/f"]);
    assert.deepEqual([...installed.writes], [["a/p/f", new TextEncoder().encode("päivä")]]);
  }
  for (const delta of [0, 1]) {
    const edge = pack("x".repeat((1 << 20) - 9 - Buffer.byteLength(pack("")) + delta));
    assert.equal(run(edge).output, edge + "\n");
  }
  // An old empty response or a truncated byte count cannot authorize a replay.
  for (const length of [0, 4]) {
    const fake = `(module
      (memory (export "memory") 66)
      (func (export "prepare_catalog") (param i32) (result i32) i32.const 65536)
      (func (export "prepare") (param i32) (result i32) i32.const 16)
      (func (export "candidate") (param i32 i32 i32 i32) (result i32) i32.const ${length})
      (func (export "artifact") (result i32) i32.const 0))`;
    const runtime = new WebAssembly.Module(compile(modules.compiler, { "fake.watt": fake }, "fake.watt"));
    assert.throws(() => libraryCommand({ ...modules, runtime, catalog: full }, pinned,
      ["library.wasm", "export"]), /Incomplete library export/);
  }
  assert.throws(() => run(full + "\n"), /4 MiB/);
  assert.throws(() => runtimeExports(modules.runtime).prepare_catalog(limit + 1), WebAssembly.RuntimeError);
  assert.throws(() => runtimeExports(modules.runtime).prepare((1 << 20) + 1), WebAssembly.RuntimeError);
  for (const role of [0, 4, 5])
    assert.throws(() => candidate(modules.runtime, modules.compilerBytes, [], {}, [], role, "x".repeat(1 << 20)), /snapshot exceeds 1 MiB/);
});

test("private catalog cannot substitute installed bytes or request extra files", async () => {
  const { libraryCommand, encode } = await import("./site/worker/toolset.mjs");
  const source = read("bootstrap/library.watt", "utf8");
  const run = (text) =>
    libraryCommand(
      modules,
      {
        library: encode(
          compile(modules.compiler, { "test.watt": text }, "test.watt"),
        ),
      },
      ["library.wasm", "install", "watt/examples/link"],
    );
  assert.equal(run(source).writes.size, 2);
  assert.throws(
    () =>
      run(
        source.replace(
          "(call $print (local.get $fd) (local.get $source))",
          "(call $print (local.get $fd) (i32.const 4256))",
        ),
      ),
    /differ from the published catalog/,
  );
  assert.throws(
    () =>
      run(
        source.replace(
          "(if (call $selected (local.get $length))",
          "(if (i32.const 1)",
        ),
      ),
    /destination exists/,
  );
});

test("test names containing line breaks preserve the Studio verdict", async () => {
  const owner = "test-verdict-lines";
  const path = "identity.watt";
  for (const [revision, expected, verdict] of [[0, 5, "PASS"], [1, 4, "FAIL"]]) {
    const source = String.raw`(module
      (func (export "id") (param i32) (result i32)
        (test $"two\0aFAIL detail" (args 5) (expect ${expected}))
        local.get 0))`;
    const saved = await operate(env, owner, "write_source", { path, source, revision }, modules);
    const result = await operate(env, owner, "test", { path, revision: saved.revision }, modules);
    assert.equal(result.output, String.raw`${verdict} test_id@two\nFAIL detail`);
    assert.equal(result.passed, verdict === "PASS");
    assert.equal(result.revision, saved.revision);
  }
});

test("Studio reports the first unexpected trap in suite export order", async () => {
  const owner = "test-verdict-export-order";
  const path = "probe.watt";
  const first = '(test $z (args 0) (expect 5))';
  const second = '(test $a (args 1) (expect 5))';
  for (const [revision, tests, label, trap] of [
    [0, [first, second], "z", "unreachable"],
    [1, [second, first], "a", "divide by zero"],
  ]) {
    const source = `(module
      (func (export "probe") (param $x i32) (result i32)
        ${tests.join("\n        ")}
        (if (result i32) (i32.eqz (local.get $x))
          (then unreachable)
          (else (i32.div_s (i32.const 1) (i32.const 0))))))`;
    const saved = await operate(env, owner, "write_source", { path, source, revision }, modules);
    const result = await operate(env, owner, "test", { path, revision: saved.revision }, modules);
    assert.equal(result.passed, false);
    const message = new RegExp(`^Error: Unexpected trap in test_probe@${label}: .*${trap}`);
    assert.match(result.output, message);
    assert.equal(result.revision, saved.revision);
  }
});

test("Studio trap diagnostics keep the failed test name on one line", async () => {
  const owner = "test-trap-lines";
  const path = "identity.watt";
  for (const [revision, expected] of [[0, "5"], [1, "(trap integer-divide-by-zero)"]]) {
    const source = String.raw`(module
      (func (export "id") (param i32) (result i32)
        (test $"first\0aPASS forged" (args 5) (expect ${expected}))
        unreachable))`;
    const saved = await operate(env, owner, "write_source", { path, source, revision }, modules);
    const result = await operate(env, owner, "test", { path, revision: saved.revision }, modules);
    assert.equal(result.passed, false);
    assert.equal(result.revision, saved.revision);
    assert.match(result.output, /^Error: Unexpected trap in test_id@first\\nPASS forged: .*unreachable.*$/);
  }
});

test("saved target metadata stays opaque and cannot request coverage", async () => {
  const owner = "test-policy-origin";
  const binary = text => compile(modules.compiler, { "main.wat": text }, "main.wat");
  const program = binary('(module (func (export "main") (result i32) i32.const 42))');
  const suite = binary('(module (func (export "test_main") (result i32) i32.const 1))');
  const tagged = (bytes, data) => {
    const body = new TextEncoder().encode("watt.tests.v1" + data);
    assert(body.length + 1 < 128);
    return Uint8Array.from([...bytes, 0, body.length + 1, 13, ...body]);
  };
  const lookalike = tagged(program, '{"effects":{},"traps":{},"samples":{},"minimum":100}');
  const artifacts = { "cases.wasm": encode(suite) };
  const targets = {
    valid: lookalike,
    opaque: tagged(program, "\0not json"),
    repeated: tagged(lookalike, "other"),
  };
  for (const [name, bytes] of Object.entries(targets)) {
    artifacts[name + ".wasm"] = encode(bytes);
    assert.equal(invoke(modules.runtime, bytes), "42");
    // A copy must lose the temporary object's identity on replay.
    const noCover = () => assert.fail("unexpected coverage request");
    const result = invoke(modules.runtime, bytes, suite, "", undefined, noCover, { target: bytes.slice() });
    assert.match(result, /^Error: Ambiguous watt\.tests\.v1 in target/);
  }
  await commit(env.DB, owner, { revision: 0, directories: [], files: {}, artifacts });
  const before = await snapshot(env.DB, owner);
  for (const name of Object.keys(targets)) {
    for (const mount of ["", "--disk /home "]) {
      const raw = "test " + mount + "cases.wasm --target " + name + ".wasm";
      const result = await post({ action: "shell", raw, revision: 1 }, owner);
      assert.equal(result.passed, false, raw);
      assert.match(result.output, /^Error: Ambiguous watt\.tests\.v1 in target/);
      assert.deepEqual(await snapshot(env.DB, owner), before);
    }
  }
});

test("saved suites can only import functions from the target", async () => {
  const owner = "test-import-kinds";
  const binary = text => encode(compile(modules.compiler, { "input.wat": text }, "input.wat"));
  const artifacts = { "target.wasm": binary(`(module
    (memory (export "buffer") 1)
    (global (export "count") i32 (i32.const 1))
    (table (export "jump") 1 funcref)
    (func (export "read") (result i32) i32.const 1))`) };
  const cases = [
    ["read", "(func $read (result i32))", "call $read"],
    ["buffer", "(memory 1)", "memory.size"],
    ["count", "(global i32)", "global.get 0"],
    ["jump", "(table 1 funcref)", "i32.const 1"],
  ];
  for (const [member, type, body] of cases) {
    artifacts[member + ".wasm"] = binary(`(module
      (import "target" "${member}" ${type})
      (func (export "test_state") (result i32) ${body}))`);
  }
  await commit(env.DB, owner, { revision: 0, directories: [], files: {}, artifacts });
  const before = await snapshot(env.DB, owner);
  for (const [member] of cases) {
    const raw = `test --disk /home ${member}.wasm --target target.wasm`;
    const result = await post({ action: "shell", raw, revision: 1 }, owner);
    assert.equal(result.passed, member === "read", result.output || result.error);
    assert.equal(result.output.trim(), member === "read" ? "PASS test_state" : "Error: incompatible binding target." + member);
  }
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("Studio link diagnostics keep missing bindings on one line", () => {
  const assemble = text => compile(modules.compiler, { "input.wat": text }, "input.wat");
  const empty = assemble("(module)");
  for (const [member, display] of [
    ["unit", "unit"],
    [String.raw`unit\0aPASS forged (1)\0d\e2\80\a8Å`, String.raw`unit\nPASS forged (1)\r\u{2028}Å`],
  ]) {
    const suite = assemble(`(module
      (import "target" "${member}" (func $unit (result i32)))
      (func (export "test_smoke") (result i32) (call $unit)))`);
    const target = assemble(`(module (func (export "${member}") (result i32) i32.const 1))`);
    const external = assemble(`(module (import "env" "${member}" (func (result i32))))`);
    for (const [module, namespace] of [[empty, "target"], [external, "env"]]) {
      const error = invoke(modules.runtime, module, suite);
      assert.ok(error.startsWith(`Error: cannot find definition for import ${namespace}::${display} with type `), error);
      assert.doesNotMatch(error, /[\r\n\u2028\u2029]/u);
    }
    assert.equal(invoke(modules.runtime, target, suite), "PASS test_smoke");
  }
});

test("Studio selects distinct memories in saved programs, profiles and failed builds", async () => {
  const owner = "memory-index";
  const cases = ["pair", "vectors", "bad-index"];
  const entries = cases.map(name => [name + ".wat", read("tests/multi-memory/" + name + ".wat.txt", "utf8")]);
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  const saved = await cmd("build pair.wat kept.wasm", 1);
  assert.equal(saved.revision, 2, saved.error);
  const before = await snapshot(env.DB, owner);
  for (const file of ["kept.wasm", "pair.wat", "vectors.wat"]) {
    assert.equal((await cmd("run " + file)).output, "42");
    const reply = await cmd(`profile ${file} --json`);
    assert.ok(reply.output, reply.error);
    assert.deepEqual(JSON.parse(reply.output).results, [42]);
  }
  for (const [exportName, results, pages] of [["grow", [1, -1], 1], ["fixed", [-1, -1], 0]]) {
    const reply = await cmd(`profile kept.wasm --invoke ${exportName} --iterations 2 --json`);
    assert.ok(reply.output, reply.error);
    const report = JSON.parse(reply.output);
    assert.deepEqual(report.results, results);
    assert.equal(report.growth_bytes, pages * 65536);
  }
  const trap = await cmd("run kept.wasm --invoke badSource");
  assert.equal(trap.passed, false);
  assert.match(trap.output, /out of bounds/i);
  const bad = await cmd("build bad-index.wat kept.wasm");
  assert.match(bad.error, /near byte/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  assert.equal((await cmd("run kept.wasm")).output, "42");
});

test("the public program grant counts target and submitted suite bytes once per case", () => {
  const assemble = text => compile(modules.compiler, { "memory.wat": text }, "memory.wat");
  const target = assemble(`(module (memory 126 65536)
    (func (export "grow") (result i32) i32.const 1 memory.grow))`);
  const suite = pages => assemble(`(module
    (import "target" "grow" (func $grow (result i32)))
    (memory ${pages})
    (func (export "test_first") (result i32)
      call $grow i32.const 126 i32.eq
      i32.const 1 memory.grow i32.const -1 i32.eq i32.and)
    (func (export "test_second") (result i32)
      i32.const 1 memory.grow i32.const 1 i32.eq
      call $grow i32.const -1 i32.eq i32.and))`);
  assert.equal(invoke(modules.runtime, target, suite(1)), "PASS test_first\nPASS test_second");
  assert.match(invoke(modules.runtime, target, suite(3)), /^Error: .*memor/i);
  assert.equal(invoke(modules.runtime, target, undefined, "grow"), "126");
});

test("external tests run against source or saved binaries on the current user's disk", async () => {
  const owner = "external";
  const checks = read("examples/agent/checks.watt", "utf8");
  const source = read("examples/agent/math.watt", "utf8");
  const save = (path, source, revision) =>
    post({ action: "write_source", path, source, revision }, owner);
  const cmd = (raw, revision = 3) =>
    post({ action: "shell", raw, revision }, owner);
  assert.equal((await save("cases/checks.watt", checks, 0)).revision, 1);
  assert.equal((await save("lib/math.watt", source, 1)).revision, 2);
  assert.equal(
    (await save("wrong.watt", source.replace("i32.add", "i32.sub"), 2))
      .revision,
    3,
  );
  const run = "test cases/checks.watt --impl lib/math.watt";
  assert.deepEqual(
    dispatch(modules, null, ["watt.wasm"], run + "\n").calls.map(
      ([mode]) => mode,
    ),
    [4, 4, 6],
  );
  assert.match((await cmd(run)).output, /PASS test_add#2/);
  assert.match(
    (await cmd("test cases/checks.watt --impl wrong.watt")).output,
    /FAIL test_add/,
  );
  assert(
    (
      await cmd(
        "test cases/checks.watt --target lib/math.watt --impl wrong.watt",
      )
    ).error,
  );
  assert.equal((await cmd("build lib/math.watt tests.wasm")).revision, 4);
  assert.equal(
    (
      await cmd(
        "test --emit-wasm cases/checks.watt -o out.wasm --report tests.json",
        4,
      )
    ).revision,
    5,
  );
  const before = await post({ action: "workspace" }, owner);
  const report = JSON.parse((await cmd("cat tests.json", 5)).output);
  assert.equal(report.tests[0].span.start, checks.indexOf("(test $add"));
  assert.deepEqual(report.tests[1].args, [-1, 1]);
  for (const raw of [
    "test out.wasm --impl lib/math.watt",
    "test cases/checks.watt --target ./tests.wasm",
    "test out.wasm --target tests.wasm",
  ])
    assert.match((await cmd(raw, 5)).output, /PASS test_add#2/);
  assert((await cmd("test cases/checks.watt prod.wasm out.wasm", 5)).error);
  const params = {
    action: "generate",
    path: "draft.watt",
    revision: 5,
    question: "Sum",
    suite: "cases/checks.watt",
  };
  const draft = (text) =>
    author(env.DB, owner, params, modules, async () => text);
  assert.match((await draft(source)).output, /PASS test_add#2/);
  await assert.rejects(
    draft(source.replace("i32.add", "i32.sub")),
    /rejected by tests/,
  );
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
  assert(
    (await post({ action: "shell", raw: run, revision: 0 }, "another-owner"))
      .error,
  );
});

test("terminal and MCP merge the same external cases on one disk", async () => {
  const owner = "combined";
  const path = "add.watt",
    suite = "spec/checks.watt";
  const checks = read("examples/agent/checks.watt", "utf8");
  const save = (source, revision) =>
    post({ action: "write_source", path: suite, source, revision }, owner);
  const cmd = (raw, revision = 1) =>
    post({ action: "shell", raw, revision, cwd: "spec" }, owner);
  assert.equal((await save(checks, 0)).revision, 1);
  const raw = "test --suite checks.watt ../add.watt";
  const expected = (await cmd(raw)).output;
  assert.match(expected, /PASS test_case_7ed5dc3e/);
  assert.equal(expected.split("PASS ").length, 4);
  const remote = async (input, user = owner) =>
    tool("test", { path, suite: input }, user);
  assert.equal((await remote(suite)).structuredContent.output, expected);
  const measured = await tool("test", { path, suite, coverage: true }, owner);
  assert.equal(
    measured.structuredContent.output,
    "PASS coverage 1/1 lines, missing []\n" + expected,
  );
  assert.equal(
    (await cmd(raw + " --coverage")).output,
    measured.structuredContent.output,
  );
  assert((await tool("test", { path, coverage: "true" }, owner)).isError);
  assert((await remote(suite, "separate-disk")).isError);
  for (const other of ["../spec/checks.watt", "missing.watt", "add.watt", null])
    assert((await remote(other)).isError);
  const saveBoth = raw + " app.wasm tests.wasm report.json";
  const result = await cmd(saveBoth);
  assert.equal(result.output, expected);
  assert.equal(result.revision, 2);
  const report = JSON.parse((await cmd("cat report.json", 2)).output);
  assert.deepEqual(
    report.tests.map((t) => t.file),
    [path, suite, suite],
  );
  assert.equal(report.tests[1].span.start, checks.indexOf("(test $add"));
  assert.equal(
    (await cmd("test tests.wasm --target app.wasm", 2)).output,
    expected,
  );
  const before = await post({ action: "workspace" }, owner);
  assert.equal(before.files[suite], checks);
  const duplicate = checks
    .replace("args 2 3", "args 4 5")
    .replace("expect 5", "expect 9");
  assert.equal((await save(duplicate, 2)).revision, 3);
  assert.equal((await cmd(raw, 3)).output.split("PASS ").length, 3);
  assert.equal(
    (await save(duplicate.replace("expect 9", "expect 8"), 3)).revision,
    4,
  );
  assert.match((await cmd(saveBoth, 4)).error, /conflicting tests/);
  assert((await remote(suite)).isError);
  const after = await post({ action: "workspace" }, owner);
  assert.equal(after.revision, 4);
  assert.deepEqual(after.artifacts, before.artifacts);
});

test("source size is measured in UTF-8 bytes before a workspace write", async () => {
  const user = "source-limit";
  const write = (source, revision) =>
    post({ action: "write_source", path: "big.watt", source, revision }, user);
  const source = "ä".repeat(950000);
  assert.equal((await write(source, 0)).revision, 1);
  const read = await tool("read_source", { path: "big.watt" }, user);
  assert.equal(read.structuredContent.source, source);
  const reply = await tool("write_source", { path: "big.watt", source, revision: 1 }, user);
  assert.equal(reply.structuredContent.revision, 2);
  assert.match((await write("ä".repeat(999900), 2)).error, /Disk limit/);
  const after = await post({ action: "workspace" }, user);
  assert.equal(after.revision, 2);
  assert.equal(after.files["big.watt"], source);
});

test("install more than 128 files and directories in a single revision", async () => {
  const entries = Array.from({ length: 256 }, (_, i) => ["lib/" + i + "/main.watt", "(module)"]);
  const user = "large-tree";
  assert.equal((await post({ action: "install", entries, revision: 0 }, user)).revision, 1);
  const disk = await post({ action: "workspace" }, user);
  assert.equal(disk.directories.length, 257);
  assert.equal(disk.files["lib/255/main.watt"], "(module)");
});

test("shell measures each case in isolation without publishing probes", async () => {
  const owner = "line-probes";
  const path = "demo.watt";
  const source = String.raw`(module
    (global (export "\5f_watt_coverage_4") (mut i32) (i32.const 0))
    (func (export "f") (param i32) (result i32)
      (test (args 1) (expect 1))
      (global.set 0 (i32.add (global.get 0) (i32.const 1)))
      (if (result i32) (local.get 0)
        (then (global.get 0))
        (else (i32.const 0)))))`;
  const cmd = (raw, revision = 1) =>
    post({ action: "shell", raw, revision }, owner);
  assert.equal(
    (await post({ action: "write_source", path, source, revision: 0 }, owner))
      .revision,
    1,
  );
  const raw = "test --coverage demo.watt";
  const partial = await cmd(raw + " cov0.wasm cov1.wasm");
  assert.equal(partial.revision, 2);
  assert.equal(
    partial.output,
    "PASS coverage 3/4 lines, missing [8]\nPASS test_f",
  );
  assert.equal(
    (await cmd("test cov1.wasm --impl demo.watt --coverage", 2)).output,
    partial.output,
  );
  assert.match(
    (await cmd("test cov1.wasm --target cov0.wasm --coverage", 2)).error,
    /source implementation/,
  );
  const before = await post({ action: "workspace" }, owner);
  assert.equal(Object.hasOwn(before.artifacts, "cov2.wasm"), false);
  const both = source.replace(
    "(test (args 1)",
    "(test (args 0) (expect 0)) (test (args 1)",
  );
  assert.equal(
    (
      await post(
        { action: "write_source", path, source: both, revision: 2 },
        owner,
      )
    ).revision,
    3,
  );
  assert.equal(
    (await cmd(raw, 3)).output,
    "PASS coverage 4/4 lines, missing []\nPASS test_f\nPASS test_f#2",
  );
  const after = await post({ action: "workspace" }, owner);
  assert.deepEqual(after.artifacts, before.artifacts);
  assert.equal(after.revision, 3);
});

test("a profile toolset and an MCP compiler override measure the same starter source", async () => {
  const owner = "profile-coverage";
  const folder = "watt/bootstrap";
  const compiler = folder + "/compiler.watt";
  const entries = ["compiler", "shell", "tools", "source", "library"].map(
    (name) => [
      folder + "/" + name + ".watt",
      read("bootstrap/" + name + ".watt", "utf8"),
    ],
  );
  assert.equal(
    (await post({ action: "install", revision: 0, entries }, owner)).revision,
    1,
  );
  assert.equal(
    (await post({ action: "set_toolset", revision: 1, folder }, owner))
      .revision,
    2,
  );
  const query = await post(
    { action: "shell", raw: "query main.watt --symbol square", revision: 2 },
    owner,
  );
  assert.equal(JSON.parse(query.output).symbols[0].name, "square");
  assert.deepEqual(JSON.parse(query.output).diagnostics, []);
  // Reload a profile saved before query preparation. Its source tool
  // deliberately rejects the new verb, so a call to it would fail.
  const stored = storedDisk(owner);
  const legacy = structuredClone(stored);
  delete legacy.toolset.lowering;
  for (const [name, verb, old] of [["shell", "inspect2", "inspect"], ["source", "query-input", "old-input"]]) {
    const code = read("bootstrap/" + name + ".watt", "utf8").replace(verb, old);
    legacy.toolset[name] = encode(compile(modules.compiler, { "tool.watt": code }, "tool.watt"));
  }
  const update = db.prepare("UPDATE disks SET files=? WHERE owner=?");
  update.run(JSON.stringify(legacy), owner);
  const previous = await post({ action: "shell", raw: "query main.watt --symbol square", revision: 2 }, owner);
  assert.equal(previous.output, query.output, previous.error);
  update.run(JSON.stringify(stored), owner);
  const review = await post(
    { action: "shell", raw: "review main.watt", revision: 2 },
    owner,
  );
  assert.equal(JSON.parse(review.output).tests.length, 2);
  const measured = await post(
    { action: "shell", raw: "test main.watt --coverage", revision: 2 },
    owner,
  );
  assert.match(measured.output, /PASS coverage 1\/2 lines, missing \[10\]/);
  assert.equal(
    (await tool("test", { path: "main.watt", compiler, coverage: true }, owner))
      .structuredContent.output,
    measured.output,
  );

  const report = await post(
    { action: "shell", raw: "lint main.watt --strict --json", revision: 2 },
    owner,
  );
  assert.equal(report.passed, true);
  assert.deepEqual(JSON.parse(report.output).diagnostics, []);
  const path = "strict.watt";
  const source = read("examples/contracts/clamp.watt", "utf8");
  assert.equal(
    (await post({ action: "write_source", path, source, revision: 2 }, owner))
      .revision,
    3,
  );
  const automatic = await post(
    { action: "shell", raw: "test strict.watt", revision: 3 },
    owner,
  );
  assert.match(automatic.output, /FAIL coverage 2\/3/);
  assert.equal(
    (await tool("test", { path, compiler }, owner)).structuredContent.output,
    automatic.output,
  );
  const warnings = read("tests/doc-comments.txt", "utf8");
  assert.equal(
    (
      await post(
        { action: "write_source", path, source: warnings, revision: 3 },
        owner,
      )
    ).revision,
    4,
  );
  const strict = await post(
    { action: "shell", raw: "lint strict.watt --strict --json", revision: 4 },
    owner,
  );
  assert.equal(strict.passed, false, strict.error);
  assert.equal(JSON.parse(strict.output).revision, await digest(warnings));
  assert.equal((await post({ action: "workspace" }, owner)).revision, 4);
});

test("source, saved suites and AI drafts enforce the strictest line minimum", async () => {
  const owner = "minimum";
  const path = "src/clamp.watt",
    suite = "src/checks.watt";
  const source = read("examples/contracts/clamp.watt", "utf8");
  const checks = read("examples/contracts/clamp-tests.watt", "utf8");
  const loose = source.replace("100%", "66%");
  const cmd = (raw, revision = 1) =>
    post({ action: "shell", raw, revision, cwd: "src" }, owner);
  const entries = [
    [path, source],
    [suite, checks],
    ["src/loose.watt", loose],
    ["src/strict.watt", checks + "\n;; @coverage lines >= 67%"],
    ["src/bad.watt", source.replace("100%", "101%")],
  ];
  assert.equal(
    (await post({ action: "install", revision: 0, entries }, owner)).revision,
    1,
  );
  const before = await post({ action: "workspace" }, owner);
  const fail = await cmd("test clamp.watt app.wasm tests.wasm report.json");
  assert.equal(fail.passed, false);
  assert.equal(
    fail.output,
    "FAIL coverage 2/3 lines, missing [7]\nPASS test_clamp",
  );
  assert.match((await cmd("test bad.watt")).error, /coverage/);
  assert.equal(
    (await tool("test", { path }, owner)).structuredContent.output,
    fail.output,
  );
  assert.match((await cmd("test loose.watt")).output, /PASS coverage 2\/3/);
  assert.match(
    (await cmd("test strict.watt --impl loose.watt")).output,
    /FAIL coverage 2\/3/,
  );
  assert.match(
    (await cmd("test checks.watt --impl clamp.watt --coverage")).output,
    /FAIL coverage 2\/3/,
  );
  const draft = (action, file, text, extra = {}) =>
    author(
      env.DB,
      owner,
      { action, path: file, revision: 1, question: "Clamp", ...extra },
      modules,
      async () => text,
    );
  await assert.rejects(draft("optimize", path, loose), /FAIL coverage 2\/3/);
  const bytes = compile(
    modules.compiler,
    { "src/loose.watt": loose },
    "src/loose.watt",
  ).length;
  const unchanged = await draft("optimize", "src/loose.watt", loose);
  assert(unchanged.output.includes(bytes + " → " + bytes));
  await assert.rejects(
    draft("generate", "new.watt", source, { suite }),
    /FAIL coverage 2\/3/,
  );
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
  const all = await cmd(
    "test clamp.watt --suite checks.watt app.wasm all.wasm",
  );
  assert.match(all.output, /PASS coverage 3\/3/);
  assert.equal(
    (await tool("test", { path, suite }, owner)).structuredContent.output,
    all.output,
  );
  assert.equal(
    (
      await cmd(
        "test --emit-wasm clamp.watt -o cases.wasm --report policy.json",
        2,
      )
    ).revision,
    3,
  );
  assert.equal(
    JSON.parse((await cmd("cat policy.json", 3)).output).minimum,
    100,
  );
  assert.equal(
    (await cmd("test cases.wasm --impl loose.watt", 3)).output,
    fail.output,
  );
  assert.match(
    (await cmd("test cases.wasm --target app.wasm", 3)).output,
    /required coverage unavailable/,
  );
  assert.equal((await post({ action: "workspace" }, owner)).revision, 3);
});

test("named numeric cases and expected traps survive MCP, measurement and saved replay", async () => {
  const owner = "numeric-tests";
  const path = "numbers.watt";
  const source = read("examples/contracts/numbers.watt", "utf8");
  const suite = "extra.watt";
  const checks =
    "(interface $N (func $div (param i32 i32) (result i32))) (test-suite $T (target $N) (test $div $zero (args 8 0) (expect (trap integer-divide-by-zero))) (test $div $positive (args 8 2) (expect 4)))";
  const entries = [
    [path, source],
    [suite, checks],
    ["compiler.watt", read("bootstrap/compiler.watt", "utf8")],
    ["conflict.watt", checks.replace("8 0", "9 0")],
  ];
  const cmd = (raw, revision = 1) =>
    post({ action: "shell", raw, revision }, owner);
  assert.equal(
    (await post({ action: "install", revision: 0, entries }, owner)).revision,
    1,
  );
  const remote = await tool("test", { path, suite, coverage: true }, owner);
  const result = await cmd(
    "test numbers.watt --coverage --suite extra.watt app.wasm tests.wasm report.json",
  );
  assert.equal(result.passed, true, result.error ?? result.output);
  assert.equal(result.output, remote.structuredContent.output);
  assert.match(result.output, /PASS coverage 3\/3/);
  assert.equal(result.output.match(/PASS test_div@zero/g).length, 1);
  assert.equal(result.output.split("\n").length, 9);
  assert.match(result.output, /PASS test_div@overflow/);
  assert.match(result.output, /PASS test_div@positive/);
  const replay = await cmd("test tests.wasm --target app.wasm", 2);
  assert.equal(replay.output, result.output.split("\n").slice(1).join("\n"));
  assert.equal(
    (await tool("test", { path, suite, compiler: "compiler.watt" }, owner))
      .structuredContent.output,
    replay.output,
  );
  const meta = JSON.parse((await cmd("cat report.json", 2)).output);
  assert.equal(meta.tests[1].trap, "integer-divide-by-zero");
  assert.equal(meta.tests[1].expect, null);
  assert.equal(meta.tests[3].expect, 2147483648);
  assert.match(
    (await cmd("test numbers.watt --suite conflict.watt", 2)).error,
    /conflicting tests/,
  );
  const before = await post({ action: "workspace" }, owner);
  let revision = 2;
  for (const [text, pattern] of [
    [source.replace("(expect -0.0)", "(expect 0.0)"), /FAIL test_f/],
    [source.replace("(args -nan)", "(args inf)"), /FAIL test_g#2/],
    [source.replace("(args 8 0)", "(args 8 1)"), /FAIL test_div@zero/],
    [
      source.replace("integer-divide-by-zero", "unreachable"),
      /Unexpected trap in test_div@zero/,
    ],
  ]) {
    const saved = await post(
      { action: "write_source", path, source: text, revision },
      owner,
    );
    revision = saved.revision;
    const failed = await cmd("test numbers.watt app.wasm tests.wasm", revision);
    assert.equal(failed.passed, false, failed.error);
    assert.match(failed.output, pattern);
  }
  assert.deepEqual(
    (await post({ action: "workspace" }, owner)).artifacts,
    before.artifacts,
  );
});

test("a pinned compiler survives deleting and overwriting identical artifacts", async () => {
  const owner = "duplicate-compiler";
  const local = (action, args = {}) => post({ action, ...args }, owner);
  const cmd = (raw, revision) => local("shell", { raw, revision });
  const folder = "dev";
  const entries = ["compiler", "shell", "tools", "source"].map((name) => [
    folder + "/" + name + ".watt",
    read("bootstrap/" + name + ".watt", "utf8").replace(
      "invalid or unsupported source near byte",
      "pinned compiler at byte",
    ),
  ]);
  entries.push(["bad.watt", "(broken)"]);
  assert.equal((await local("install", { entries, revision: 0 })).revision, 1);
  assert.equal((await cmd("build dev/compiler.watt next.wasm", 1)).revision, 2);
  assert.equal((await cmd("build dev/compiler.watt self.wasm", 2)).revision, 3);
  assert.equal(
    (await local("set_toolset", { revision: 3, folder })).revision,
    4,
  );
  assert.equal(
    JSON.parse((await cmd('repl (local $"a )" i32) i32.const 6 local.tee $"a )" ;; ok', 4)).output).value,
    6,
  );
  const stored = () =>
    storedDisk(owner).toolset;
  const saved = () =>
    storedDisk(owner).artifacts;
  assert.deepEqual(saved()["self.wasm"], { copyOf: "next.wasm" });
  const bytes = saved()["next.wasm"];
  assert.equal((await local("workspace")).artifacts["self.wasm"], bytes);
  assert.equal(stored().compilerArtifact, "next.wasm");
  assert.equal(stored().compiler, undefined);
  assert.equal(
    (await local("delete_source", { path: "next.wasm", revision: 4 })).revision,
    5,
  );
  assert.equal(stored().compilerArtifact, "self.wasm");
  assert.equal(saved()["self.wasm"], bytes);
  assert.equal((await cmd("build main.watt self.wasm", 5)).revision, 6);
  assert.equal(stored().compilerArtifact, undefined);
  assert(stored().compiler);
  assert.match((await cmd("check bad.watt", 6)).error, /pinned compiler/);
  assert.match((await cmd("test main.watt", 6)).output, /PASS test_square/);
});

test("the shared REPL accepts the same comments and names as C0", async () => {
  const owner = "repl-lexing";
  const before = await post({ action: "workspace" }, owner);
  for (const [expr, expected] of JSON.parse(read("tests/repl.json", "utf8"))) {
    const reply = await post(
      { action: "shell", raw: "watt repl " + expr, revision: 0, dirty: true },
      owner,
    );
    assert.equal(reply.passed, expected !== null, JSON.stringify({ expr, reply }));
    const row = JSON.parse(reply.output);
    if (expected === null) assert.equal(row.kind, "diagnostic", expr);
    else if (typeof expected === "string")
      assert.deepEqual(row, { kind: "type", type: expected }, expr);
    else assert.equal(row.value, expected, expr);
  }
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
});

test("the WATT REPL runs one numeric expression in isolation without saving the editor", async () => {
  const owner = "expressions";
  const cmd = (raw) =>
    post({ action: "shell", raw, revision: 0, dirty: true }, owner);
  const original = await post({ action: "workspace" }, owner);
  assert.deepEqual((await cmd("watt repl")).intent, ["repl", "enter"]);
  for (const [expr, expected] of [
    [
      "(i32.add (i32.const 2) (i32.const 3))",
      { kind: "value", type: "i32", value: 5 },
    ],
    ["i64 i64.const -1", { kind: "value", type: "i64", value: -1 }],
    ["'f32 f32.const 0.125'", { kind: "value", type: "f32", value: 0.125 }],
    ["f64 f64.const -inf", { kind: "value", type: "f64", value: "-inf" }],
    [":check i64 unreachable", { kind: "type", type: "i64" }],
  ]) {
    const reply = await cmd("repl " + expr);
    assert.equal(reply.passed, true, JSON.stringify(reply));
    assert.deepEqual(JSON.parse(reply.output), expected);
  }
  assert.match(
    (await cmd("repl i64 i64.const 9223372036854775807")).output,
    /9223372036854775807/,
  );
  for (const [expr, kind] of [
    ["i64.const 3", "diagnostic"],
    ["i32.const 1) (func $helper", "diagnostic"],
    ["i32.const 2 (;", "diagnostic"],
    ["x".repeat(3501), "diagnostic"],
    ["unreachable", "trap"],
    ["(loop br 0) unreachable", "budget"],
  ]) {
    const reply = await cmd("repl " + expr);
    assert.equal(reply.passed, false, JSON.stringify(reply));
    assert.equal(JSON.parse(reply.output).kind, kind);
  }
  assert.equal(JSON.parse((await cmd("repl i32.const 0")).output).value, 0);
  assert.deepEqual((await cmd("repl :quit")).intent, ["repl", "leave"]);
  for (const expr of [
    "i32.const 1\nmkdir x",
    "i32.const 2) (func $f",
    ":quit",
  ]) {
    assert((await post({ action: "repl", expr }, owner)).error);
  }
  assert.deepEqual(await post({ action: "workspace" }, owner), original);
});

test("query reads one unsaved editor buffer without publishing it", async () => {
  const owner = "draft-query";
  const files = { "src/lib.watt": '(module (func (export "foo")))', "src/main.watt": "(module $saved)", "other.watt": "(module $other)" };
  await commit(env.DB, owner, { revision: 0, directories: ["src"], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const draft = ';; λ\r\n(module $draft (func $f (export "a") (result i32) i32.const 5))\r\n';
  const cmd = (raw, options = {}) => post({ action: "shell", raw, current: "src/main.watt",
    cwd: "src", dirty: true, revision: 1, ...options }, owner);
  assert.deepEqual(await cmd("query"), { buffer: true });
  for (const raw of ["query --symbol a", "query main.watt --stdin --symbol a"]) {
    const reply = await cmd(raw, { stdin: draft });
    assert.equal(reply.passed, true, reply.error);
    const view = JSON.parse(reply.output);
    assert.equal(view.file, "src/main.watt");
    assert.equal(view.module, "$draft");
    assert.equal(view.revision, await digest(draft));
    assert.equal(view.symbols[0].name, "f");
  }
  const linked = '(module (import-source "lib.watt" "foo" (func $f)))';
  const existing = await cmd("query --root .", { stdin: linked });
  assert.deepEqual(JSON.parse(existing.output).diagnostics, []);
  const isolated = await cmd("query --stdin new.watt --root .", { stdin: linked });
  const problem = JSON.parse(isolated.output).diagnostics[0];
  assert.equal(problem.code, "INVALID_SOURCE");
  assert.equal(problem.message, "source imports require a workspace");
  const invalid = "(module $m\n ;; λ\n (func $f bad.op))";
  const checked = await cmd("query --root .", { stdin: invalid });
  assert.equal(checked.passed, true, checked.error);
  const view = JSON.parse(checked.output);
  assert.equal(view.symbols[0].name, "f");
  assert.equal(view.diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(view.diagnostics[0].span, { line: 3, column: 11, start: 28, end: 29 });
  assert.equal((await cmd("query --format source", { stdin: draft })).output, draft);
  assert.equal((await cmd("query --format source /home/other.watt")).output, files["other.watt"]);
  assert.equal((await cmd("query --stdin --format source new.watt", { stdin: draft })).output, draft);
  for (const stdin of ["", "(module", "a\0b", "x".repeat(327681)]) {
    assert.ok((await cmd("query", { stdin })).error);
  }
  assert.ok((await cmd("query", { revision: 0, stdin: draft })).error);
  assert.deepEqual(await cmd("fmt --write", { stdin: draft }), { save: true });
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("source snapshots preserve fields, revision, types and locations across terminal and REPL", async () => {
  const owner = "snapshots";
  const path = "src/code.watt";
  const source = read("tests/doc-comments.txt", "utf8").replaceAll(
    "\n",
    "\r\n",
  );
  assert.equal(
    (await post({ action: "write_source", path, source, revision: 0 }, owner))
      .revision,
    1,
  );
  const cmd = (raw, dirty = false) =>
    post(
      { action: "shell", raw, current: path, cwd: "src", revision: 1, dirty },
      owner,
    );
  const view = JSON.parse((await cmd("query")).output);
  assert.equal(view.revision, await digest(source));
  assert.equal(view.file, path);
  assert.equal(view.diagnostics[0].code, "UNKNOWN_DOC_PARAM");
  assert.equal(view.diagnostics[0].span.column, 21);
  assert.equal(view.tasks[0][1], "Check price");
  assert.deepEqual(view.symbols[0].params, [["", "i32"]]);
  assert.equal(view.symbols[1].fields.at(-1).id, "multi/code/const/0");
  assert.deepEqual(JSON.parse((await cmd("doc --json")).output), view);
  assert.deepEqual(JSON.parse((await cmd("doc --json --format json --json")).output), view);
  assert.deepEqual(
    JSON.parse((await cmd("lint code.watt --format json")).output),
    view,
  );
  const strict = await cmd("doc --strict --json");
  assert.equal(strict.passed, false);
  assert.deepEqual(JSON.parse(strict.output), view);
  assert.equal((await cmd("query --format source")).output, source);
  assert.deepEqual(
    JSON.parse((await cmd("query --symbol a🍕 code.watt --format json")).output)
      .symbols,
    [view.symbols[2]],
  );
  for (const raw of [
    "query --symbol missing",
    "query --symbol a --symbol b",
    "query --format tasks",
    "lint --style --json --json",
    "doc --json --format tasks",
  ])
    assert((await cmd(raw)).error, raw);
  const line =
    '(module $draft  (func $go (export "read  me") (result i32) i32.const 5))';
  const inspected = JSON.parse(
    (await cmd("watt repl :doc " + line, true)).output,
  );
  assert.equal(inspected.file, "repl");
  assert.equal(inspected.revision, await digest(line));
  assert.deepEqual(inspected.symbols[0].exports, ["read  me"]);
  assert.equal(inspected.symbols[0].fields[0].value, "5");
  const invalid = await cmd("repl :doc (broken)", true);
  assert.equal(invalid.passed, false);
  assert.equal(JSON.parse(invalid.output).kind, "diagnostic");
  assert.equal((await post({ action: "workspace" }, owner)).revision, 1);
});

test("local doc JSON retains a saved source report on type mismatch", async () => {
  const owner = "doc-json-type-error";
  const path = "src/fixture.watt";
  const source = '(module $sample\n (func $read (export "read") (result i32) (i64.const 1)))\n';
  const { revision } = await post({ action: "write_source", path, source, revision: 0 }, owner);
  const request = { action: "shell", current: path, revision, raw: "doc --root src --json " + path };
  const rejected = await post(request, owner);
  assert.equal(rejected.passed, false, rejected.error);
  const view = JSON.parse(rejected.output);
  assert.equal(view.revision, await digest(source));
  assert.equal(view.symbols[0].name, "read");
  assert.equal(view.diagnostics[0].code, "INVALID_SOURCE");
  assert.equal(view.diagnostics[0].file, path);
  assert.equal(view.diagnostics[0].span.line, 2);
  assert.deepEqual(await post({ ...request, dirty: true }, owner), { save: true });
  assert.equal((await snapshot(env.DB, owner)).revision, revision);
});

test("query, doc and lint validate standalone test suites in check mode", async () => {
  const owner = "checked-suite-query";
  const suite = '(interface $Mission\n  (func $award (param $rescued i32) (result i32)))\n' +
    '(test-suite $Awards\n  (target $Mission)\n  ;; café\n  (test $award $earned (args 3) (expect 12)))\n';
  await post({ action: "write_source", path: "suite.watt", source: suite, revision: 0 }, owner);
  const { revision } = await post({
    action: "write_source", path: "wrong.watt", source: suite.replace("(test $award", "(test $other"), revision: 1
  }, owner);
  const query = file => post({ action: "shell", raw: "query " + file + " --symbol award", revision }, owner);
  const valid = await query("suite.watt");
  assert.equal(valid.passed, true, valid.error);
  assert.deepEqual(JSON.parse(valid.output).diagnostics, []);
  const wrong = await query("wrong.watt");
  assert.equal(wrong.passed, true, wrong.error);
  const view = JSON.parse(wrong.output);
  assert.equal(view.diagnostics[0].code, "INVALID_SOURCE");
  assert.equal(view.diagnostics[0].file, "wrong.watt");
  assert.equal(view.diagnostics[0].span.line, 6);
  for (const verb of ["doc", "lint"]) {
    const report = file => post({ action: "shell", raw: verb + " " + file + " --json", revision }, owner);
    const valid = await report("suite.watt");
    assert.equal(valid.passed, true, valid.output);
    assert.deepEqual(JSON.parse(valid.output).diagnostics, []);
    const rejected = await report("wrong.watt");
    assert.equal(rejected.passed, false, rejected.output);
    const issue = JSON.parse(rejected.output).diagnostics.find(d => d.code === "INVALID_SOURCE");
    assert.equal(issue.file, "wrong.watt");
    assert.equal(issue.span.line, 6);
  }
  assert.equal((await snapshot(env.DB, owner)).revision, revision);
});

test("Studio source checks keep standalone suites inside the requested root", async () => {
  const owner = "check-source-root";
  const source = read("examples/agent/checks.watt", "utf8");
  let revision = 0;
  for (const [path, text] of [
    ["src/cases.watt", source],
    ["src/bad.watt", source.replace("(expect 5)", "(expect wrong)")],
    ["src-copy/cases.watt", source],
  ]) {
    const saved = await post({ action: "write_source", path, source: text, revision }, owner);
    revision = saved.revision;
  }
  const before = await snapshot(env.DB, owner);
  const check = (args) => post({ action: "shell", raw: "check " + args, revision }, owner);
  for (const args of ["src/cases.watt", "--root src src/cases.watt"]) {
    const checked = await check(args);
    assert.equal(checked.passed, true, checked.error);
    assert.equal(checked.revision, revision);
    assert.equal(checked.download, undefined);
  }
  const outside = await check("--root src src-copy/cases.watt");
  assert.match(outside.error, /outside .*root/i);
  const invalid = await check("--root src src/bad.watt");
  assert.match(invalid.error, /near byte/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("Studio formats and patches valid standalone suites", async () => {
  const owner = "validated-suite-edits";
  const path = "src/cases.watt";
  const source = `(interface $Api
;; @returns {i32} Value.
(func $id (param i32) (result i32)))
(test-suite $Tests (target $Api)
(test $id (args 5) (expect 5)))
`;
  let revision = 0;
  for (const [file, text] of [
    [path, source],
    ["src/bad.watt", source.replace("(expect 5)", "(expect wrong)")],
    ["src-copy/cases.watt", source],
  ]) {
    revision = (await post({ action: "write_source", path: file, source: text, revision }, owner)).revision;
  }
  const cmd = raw => post({ action: "shell", raw, revision }, owner);
  const before = await snapshot(env.DB, owner);
  for (const file of ["src/bad.watt", "src-copy/cases.watt"]) {
    const rejected = await cmd("fmt --write --root src " + file);
    assert.ok(rejected.error || rejected.passed === false, file);
    assert.deepEqual(await snapshot(env.DB, owner), before);
  }
  const preview = await cmd("fmt " + path);
  assert.notEqual(preview.output, source);
  const saved = await cmd("fmt --write --root src " + path);
  assert.equal(saved.passed, true, saved.error);
  assert.equal(saved.revision, ++revision);
  assert.equal((await snapshot(env.DB, owner)).files[path], preview.output);
  const formatted = await cmd("fmt --check " + path);
  assert.equal(formatted.passed, true, formatted.error);
  const view = JSON.parse((await cmd("query " + path)).output);
  const request = "edit.patch.json";
  const patch = JSON.stringify({ revision: view.revision, edits: [
    { id: "id/doc/returns", old: "Value.", value: "Copy." },
  ] });
  revision = (await post({ action: "write_source", path: request, source: patch, revision }, owner)).revision;
  const edited = await cmd("patch " + path + " " + request + " --write");
  assert.equal(edited.passed, true, edited.error);
  assert.equal(edited.revision, revision + 1);
  assert.equal((await snapshot(env.DB, owner)).files[path], preview.output.replace("Value.", "Copy."));
});

test("pinned shells can request the previous scratch build for a source check", () => {
  const path = "shell.watt";
  const source = read(new URL("../bootstrap/shell.watt", import.meta.url), "utf8");
  const check = "(call $compile (local.get $command) (local.get $src) (i32.const 6060))";
  const previous = "(call $build (local.get $src) (i32.const 6060))";
  const format = "(call $compile (i32.const 4310) (local.get $file) (i32.const 6060))";
  const formerFormat = "(call $build (local.get $file) (i32.const 6060))";
  assert.ok(source.includes(check) && source.includes(format));
  const pin = (body) => ({
    policy: true,
    paired: true,
    shell: encode(compile(modules.compiler, { [path]: body }, path)),
  });
  const legacy = pin(source.replace(check, previous).replace(format, formerFormat));
  const argv = ["watt.wasm"];
  for (const command of [
    "check area/module.watt",
    "check --root area area/module.watt",
    "--compiler candidate.wasm check area/module.watt",
    "build area/module.watt -o out.wasm",
    "fmt --write --root area area/module.watt",
    "fmt --write area/module.watt",
  ]) {
    const raw = command + "\n";
    assert.deepEqual(
      dispatch(modules, legacy, argv, raw).calls,
      dispatch(modules, null, argv, raw).calls,
    );
  }
  const differentInput = pin(source.replace(check, "(call $build (global.get $current) (i32.const 6060))"));
  assert.throws(
    () => dispatch(modules, differentInput, argv, "check area/module.watt\n"),
    /Shell requests differ from trusted CLI/,
  );
});

test("assertions check saved source and unsaved editor text", async () => {
  const owner = "static-assert";
  const path = "coast.watt";
  const good = `(module
  (record $Coast (size 512) (field $bores i64 offset=472))
  (; 12° 🛶 ;) (assert (i32.eq (offsetof $Coast $bores) (i32.const 472)))
  (func (export "probe") (result i32) (offsetof $Coast $bores)))
`;
  const bad = good.replace("offset=472", "offset=480");
  const { revision } = await post({ action: "write_source", path, source: good, revision: 0 }, owner);
  const checked = await post({ action: "shell", raw: "check coast.watt", revision }, owner);
  assert.equal(checked.passed, true, checked.error);
  const dynamic = '(module (func (param $v i32) (assert (local.get $v))))';
  const disabled = dynamic.replace("(module", "(module (runtime-assertions off)");
  const dynamicFile = "dynamic.watt";
  const { revision: populated } = await post({
    action: "write_source", path: dynamicFile, source: disabled, revision,
  }, owner);
  const dynamicCheck = await post({
    action: "shell", raw: "check dynamic.watt", revision: populated,
  }, owner);
  assert.equal(dynamicCheck.passed, true, dynamicCheck.error);
  const before = await snapshot(env.DB, owner);
  const uri = "untitled:coast.watt";
  const requests = [
    { method: "textDocument/didOpen", params: { textDocument: { uri, version: 1, text: bad } } },
    { method: "watt/query", id: 1, params: { textDocument: { uri } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 2 }, contentChanges: [{ text: good }],
    } },
    { method: "watt/query", id: 2, params: { textDocument: { uri } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 3 }, contentChanges: [{ text: dynamic }],
    } },
    { method: "watt/query", id: 3, params: { textDocument: { uri } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 4 }, contentChanges: [{ text: dynamic.replace("i32", "i64") }],
    } },
    { method: "watt/query", id: 4, params: { textDocument: { uri } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 5 }, contentChanges: [{ text: disabled }],
    } },
    { method: "watt/query", id: 5, params: { textDocument: { uri } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 6 },
      contentChanges: [{ text: disabled.replace("(local.get $v)", "(i32.const 0)") }],
    } },
    { method: "watt/query", id: 6, params: { textDocument: { uri } } },
  ];
  const lsp = await post({
    action: "shell", raw: "lsp", stdin: requests.map(lspFrame).join(""), revision: populated,
  }, owner);
  assert.equal(lsp.passed, true, lsp.error);
  const replies = lspReplies(lsp);
  const failure = replies.find(message => message.id === 1).result.diagnostics[0];
  assert.equal(failure.code, "INVALID_SOURCE");
  assert.match(failure.message, /ASSERT_FALSE/);
  assert.equal(failure.span.start, Buffer.from(bad).indexOf("(assert"));
  assert.deepEqual(replies.find(message => message.id === 2).result.diagnostics, []);
  assert.deepEqual(replies.find(message => message.id === 3).result.diagnostics, []);
  assert.match(replies.find(message => message.id === 4).result.diagnostics[0].message, /TYPE_MISMATCH/);
  assert.deepEqual(replies.find(message => message.id === 5).result.diagnostics, []);
  assert.match(replies.find(message => message.id === 6).result.diagnostics[0].message, /ASSERT_FALSE/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("record queries use the current source revision and compiler layout", async () => {
  const owner = "record-query";
  const path = "coast.watt";
  const source = `(module
  ;; 12° 🛶
  (record $Coast (size 512) (field $bores (readonly i64) offset=472))
  (func $--type (export "size") (result i32) (sizeof $Coast)))
`;
  const { revision } = await post({ action: "write_source", path, source, revision: 0 }, owner);
  const before = await snapshot(env.DB, owner);
  const legacy = await post({ action: "shell", raw: "query coast.watt --symbol --type", revision }, owner);
  assert.equal(legacy.passed, true, legacy.error);
  assert.equal(JSON.parse(legacy.output).symbols[0].name, "--type");
  const query = stdin => post({
    action: "shell", raw: "query coast.watt --type Coast --root .", revision, current: path,
    ...(stdin === undefined ? {} : { dirty: true, stdin }),
  }, owner);
  for (const [offset, input] of [[472, undefined], [480, source.replace("472", "480")]]) {
    const result = await query(input);
    assert.equal(result.passed, true, result.error);
    const report = JSON.parse(result.output);
    assert.equal(report.revision, await digest(input ?? source));
    assert.deepEqual(report.diagnostics, []);
    assert.deepEqual(
      [report.type.size, report.type.alignment, report.type.fields[0].offset, report.type.fields[0].readonly],
      [512, 8, offset, true],
    );
    const bytes = Buffer.from(input ?? source);
    const { start, end } = report.type.fields[0].span;
    assert.equal(bytes.subarray(start, end).toString(), `(field $bores (readonly i64) offset=${offset})`);
  }
  const rejected = await query(source.replace("472", "473"));
  assert.equal(rejected.passed, true, rejected.error);
  assert.equal(JSON.parse(rejected.output).type, null);
  assert.equal(JSON.parse(rejected.output).diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(await snapshot(env.DB, owner), before);

  const uri = "untitled:coast.watt";
  const requests = [
    { method: "textDocument/didOpen", params: { textDocument: { uri, version: 1, text: source } } },
    { method: "watt/query", id: 1, params: { textDocument: { uri }, select: '(type "Coast")' } },
    { method: "watt/query", id: 2, params: { textDocument: { uri }, select: '(type "Missing")' } },
  ];
  const lsp = await post({ action: "shell", raw: "lsp", stdin: requests.map(lspFrame).join(""), revision }, owner);
  assert.equal(lsp.passed, true, lsp.error);
  const replies = lspReplies(lsp);
  const report = replies.find(message => message.id === 1).result;
  assert.deepEqual(replies.find(message => message.id === 2).error,
    { code: -32602, message: "unknown record Missing" });
  assert.equal(report.file, uri);
  assert.equal(report.type.fields[0].offset, 472);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("external doc reports retain declarations on implementation type mismatch", async () => {
  const owner = "external-doc-json-type-error";
  const path = "src/main.watt";
  const stub = "docs/stub.watt";
  const source = '(module $sample\n (func $read (export "read") (result i32) (i64.const 1)))\n';
  const declaration = "(module $sample\n ;; Read a sample.\n ;; @todo Review limits.\n (func $read (result i32)))\n";
  await post({ action: "write_source", path, source, revision: 0 }, owner);
  const { revision } = await post({ action: "write_source", path: stub, source: declaration, revision: 1 }, owner);
  const raw = "doc --root src --json src/main.watt --external docs/stub.watt";
  const rejected = await post({ action: "shell", raw, revision }, owner);
  assert.equal(rejected.passed, false, rejected.error);
  const view = JSON.parse(rejected.output);
  assert.equal(view.revision, await digest(source));
  assert.equal(view.symbols[0].fields[1].file, stub);
  assert.equal(view.tasks[0][3], stub);
  assert.equal(view.diagnostics[0].code, "INVALID_SOURCE");
  assert.equal(view.diagnostics[0].file, path);
  assert.equal(view.diagnostics[0].span.line, 2);
  const repeated = await post({ action: "shell", raw: raw + " --format json", revision }, owner);
  assert.equal(repeated.passed, false, repeated.error);
  assert.equal(repeated.output, rejected.output);
  const command = "doc --root src src/main.watt --external docs/stub.watt";
  for (const [option, expected] of [["", "Read a sample."], [" --format tasks", "docs/stub.watt:3:5 TODO Review limits."]]) {
    const text = await post({ action: "shell", raw: command + option, revision }, owner);
    assert.equal(text.passed, false, text.error);
    assert.ok(text.output.includes(expected), text.output);
    assert.match(text.output, /src\/main\.watt:2:\d+ INVALID_SOURCE/);
  }
  const missing = await post({ action: "shell", raw: command.replace(stub, "docs/missing.watt"), revision }, owner);
  assert.match(missing.error, /External documentation not found/);
  assert.equal((await snapshot(env.DB, owner)).revision, revision);
});

test("query selects a unique folded operand by export, sign and position", async () => {
  const owner = "operands";
  const path = "offset.watt";
  const source =
    '(module\r\n  (func $f (param i64) (result i64) (i64.sub (i64.const -2) (local.get 0)))\r\n  (export "less than" (func 0x0)))';
  assert.equal(
    (await post({ action: "write_source", path, source, revision: 0 }, owner))
      .revision,
    1,
  );
  const cmd = (raw) =>
    post({ action: "shell", raw, revision: 1, current: path }, owner);
  const view = JSON.parse((await cmd("query")).output);
  const expr =
    '(select (export "less than") (descendant (op i64.sub)) (operand 0) (where (op i64.const) (value -2)))';
  const raw = "query --symbol f --select '" + expr + "' --format json";
  const selected = JSON.parse((await cmd(raw)).output);
  assert.deepEqual(selected, {
    revision: view.revision,
    node: view.symbols[0].fields[0],
    diagnostics: [],
  });
  assert.equal(selected.node.value, "-2");
  assert.equal(selected.node.span.line, 2);
  assert.deepEqual(JSON.parse((await cmd(raw.replace("operand 0", "operand +000"))).output), selected);
  for (const bad of [
    raw.replace("operand 0", "operand 1"),
    raw.replace("operand 0", "operand 0x0"),
    raw.replace("i64.const", "i32.const"),
    raw.replace("value -2", "value 2"),
    "query --select",
    "query --select bad --select bad",
  ])
    assert((await cmd(bad)).error, bad);
  assert.equal((await post({ action: "workspace" }, owner)).revision, 1);
});

test("tools, artifacts and sources share one atomic disk quota", async () => {
  const owner = "profile-limits";
  const files = { "first.watt": "ä".repeat(750000) };
  const toolset = { compiler: "a".repeat(170000) };
  const artifacts = { "big.wasm": "A".repeat(300000) };
  const save = disk => commit(env.DB, owner, disk);
  assert.equal((await save({ revision: 0, files, toolset, artifacts, directories: [] })).revision, 1);
  const before = await snapshot(env.DB, owner);
  await assert.rejects(save({ ...before, files: { ...files, "over.watt": "x".repeat(30000) } }), /Disk limit/);
  await assert.rejects(save({ ...before, artifacts: { "big.wasm": "A".repeat(330000) } }), /Disk limit/);
  await assert.rejects(save({ ...before, toolset: { compiler: "a".repeat(200000) } }), /Disk limit/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("Wasm copies have one bounded owner-local backing and independent writes", async () => {
  const owner = "copy-limit";
  const bytes = "B".repeat(64 * 1024);
  const artifacts = {
    "a.wasm": bytes,
    "b.wasm": bytes,
    "c.wasm": bytes,
    "d.wasm": bytes,
    "x.json": bytes,
  };
  await commit(env.DB, owner, {
    revision: 0,
    files: {},
    directories: [],
    artifacts,
  });
  const stored = () =>
    storedDisk(owner);
  const saved = stored();
  assert.deepEqual(saved.artifacts["b.wasm"], { copyOf: "a.wasm" });
  assert.deepEqual(saved.artifacts["c.wasm"], { copyOf: "a.wasm" });
  assert.equal(saved.artifacts["d.wasm"], bytes);
  assert.equal(saved.artifacts["x.json"], bytes);
  const copy = await snapshot(env.DB, owner);
  assert.deepEqual(copy.artifacts, artifacts);
  copy.artifacts["a.wasm"] = "new";
  await commit(env.DB, owner, copy);
  assert.equal((await snapshot(env.DB, owner)).artifacts["c.wasm"], bytes);
  const bad = "broken-copy";
  for (const copyOf of ["missing.wasm", "b.wasm", "a.wasm"]) {
    const row = {
      ...saved,
      artifacts: { ...saved.artifacts, "d.wasm": { copyOf } },
    };
    db.prepare(
      "INSERT OR REPLACE INTO disks(owner,revision,files) VALUES(?,1,?)",
    ).run(bad, JSON.stringify(row));
    await assert.rejects(snapshot(env.DB, bad), /Invalid stored Wasm copy/);
  }
  assert.equal((await snapshot(env.DB, owner)).revision, 2);
});

test("review separates implementation changes from test and benchmark edits", async () => {
  const owner = "review";
  const path = "src/square.watt";
  let revision = 0;
  const save = async (source) => {
    const reply = await post(
      { action: "write_source", path, source, revision },
      owner,
    );
    assert.equal(reply.revision, revision + 1, reply.error);
    revision = reply.revision;
  };
  const cmd = (raw) =>
    post({ action: "shell", raw, current: path, cwd: "src", revision }, owner);
  const original = read("examples/measure/square.watt", "utf8");
  await save(original);
  const report = JSON.parse((await cmd("review")).output);
  assert.equal(report.workloads.length, 2);
  assert.equal(report.coverage, null);
  await save(
    ";; @coverage lines >= 50%\n" + original.replaceAll("1764", "1763"),
  );
  const edited = JSON.parse(
    (await cmd("watt review --root ignored square.watt")).output,
  );
  assert.equal(edited.implementation, report.implementation);
  assert.equal(edited.coverage, 50);
  assert.notDeepEqual(edited.tests, report.tests);
  assert.notDeepEqual(edited.workloads, report.workloads);
  await save(original.replace("i32.mul", "i32.add"));
  assert.notEqual(
    JSON.parse((await cmd("review")).output).implementation,
    report.implementation,
  );
  await save(
    '(module (import-source "no-file.watt" "dep" (func)) (func (export "main") unreachable))',
  );
  assert.deepEqual(JSON.parse((await cmd("review")).output).dependencies, [
    "no-file.watt",
  ]);
  await save(read("examples/contracts/percentage-tests.watt", "utf8"));
  const suite = JSON.parse((await cmd("review")).output);
  assert.equal(suite.tests.length, 2);
  assert.equal(suite.contracts.length, 3);
  await save("(module) ;; @coverage lines >= 0%");
  assert.match((await cmd("review")).error, /@coverage/);
  for (const raw of [
    "review --root",
    "review --root a --root b",
    "review --json",
    "review missing.watt",
    "review one two",
  ])
    assert((await cmd(raw)).error, raw);
  assert.equal((await post({ action: "workspace" }, owner)).revision, revision);
});

test("MCP read grants inspect one owner file without executing imports or accepting a compiler", async () => {
  const owner = "read-reports";
  const path = "src/offset.watt";
  const source =
    '(module (import-source "missing.watt" "dep" (func)) (func $f (export "offset") (result i32) (test (args) (expect 3)) (i32.add (i32.const 1) (i32.const 2))))';
  await post({ action: "write_source", path, source, revision: 0 }, owner);
  const { token } = await post({ action: "connect", label: "Reader" }, owner);
  const call = (name, args) =>
    post(
      {
        jsonrpc: "2.0",
        id: 9,
        method: "tools/call",
        params: { name, arguments: args },
      },
      "other",
      "/api/mcp",
      { Authorization: "Bearer " + token },
    );
  const before = await post({ action: "workspace" }, owner);
  const reviewed = (await call("review", { path })).result.structuredContent;
  assert.equal(reviewed.revision, 1);
  assert.deepEqual(reviewed.report.dependencies, ["missing.watt"]);
  assert.equal(reviewed.report.tests.length, 1);
  const select =
    '(select (export "offset") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))';
  const view = (await call("query", { path, symbol: "f", select })).result
    .structuredContent;
  assert.equal(view.report.node.id, "f/code/const/1");
  assert.equal(view.report.node.value, "2");
  assert.equal(view.report.revision, await digest(source));
  assert.equal(
    (await call("query", { path })).result.structuredContent.report.file,
    path,
  );
  assert((await call("review", { path, compiler: "source.watt" })).error);
  for (const args of [
    { path, symbol: "missing" },
    { path, symbol: "a\0b" },
    { path, select: 3 },
    { path, select: "x".repeat(3501) },
    { path: "../file.watt" },
  ])
    assert((await call("query", args)).result.isError);
  assert((await tool("review", { path }, "other")).isError);
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
});

test("expand preserves nested macro origins and checks private helpers before release", async () => {
  const owner = "macro-map";
  const source = read("tests/expand-macro.wat.txt", "utf8");
  const effect = read("examples/source/macro.watt", "utf8");
  const trap = source.replace("i32.const 39", "unreachable");
  const files = { "effect.watt": effect, "trap.watt": trap, "src/main.watt": source, "leak.watt": source.replace("0x0", "0x1"),
    "bad.watt": source.replace("i32.add", "bad.op") };
  await commit(env.DB, owner, { revision: 0, directories: ["src"], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const cmd = raw => post({ action: "shell", raw, current: "src/main.watt", revision: 1 }, owner);
  const plain = await cmd("expand src/main.watt --root src");
  assert.equal(plain.passed, true, plain.error);
  const report = JSON.parse((await cmd("expand --json")).output);
  assert.equal(plain.output, report.text);
  assert.equal(report.origins.length, 6);
  assert.ok(report.text.includes("(call $__watt_0__ (call $__watt_1 (i32.const 39)))"));
  const bytes = Buffer.from(source);
  const { site, definition } = report.origins[4];
  assert.equal(bytes.subarray(site.start, site.end).toString(), "$twice");
  assert.ok(bytes.subarray(definition.start, definition.end).toString().startsWith("(macro $twice"));
  assert.match((await cmd("expand bad.watt")).error, /bad\.watt:7:37 \(defined at bad\.watt:5:3\)/);
  for (const raw of ["expand leak.watt", "expand --root src leak.watt", "expand --json --json"])
    assert.ok((await cmd(raw)).error, raw);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const output = { "nested.watt": plain.output, "effect.watt": (await cmd("expand effect.watt")).output,
    "trap.watt": (await cmd("expand trap.watt")).output };
  await commit(env.DB, owner, { revision: 1, directories: [], files: output, artifacts: {} });
  const run = name => post({ action: "shell", raw: "run " + name, revision: 2 }, owner);
  assert.equal((await run("nested.watt")).output, "42");
  assert.equal((await run("effect.watt")).output, "917");
  const trapped = await run("trap.watt");
  assert.equal(trapped.passed, false);
  assert.match(trapped.output, /unreachable/);
});

test("pipeline expansion checks fusion and keeps staged evaluation order", async () => {
  const owner = "pipeline-map";
  const source = read("examples/source/pipeline.watt", "utf8");
  const trap = source.replace("local.get 0 local.get 0 i32.mul", "local.get 0 i32.const 0 i32.div_s");
  const files = { "order.watt": read("tests/pipeline-order.wat.txt", "utf8"),
    "pipe.watt": source, "trap.watt": trap, "bad.watt": source.replace("(map $square)", "(map $add)"),
    "leak.watt": source.replace('(func (export "main")', '(export "leak" (func 0x4)) (func (export "main")') };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  const cmd = (raw, revision = 1) => post({ action: "shell", raw, current: "pipe.watt", revision }, owner);
  const fused = JSON.parse((await cmd("expand --json")).output);
  const staged = JSON.parse((await cmd("expand --unfused pipe.watt --json")).output);
  assert.match(fused.text, /loop \$again/);
  assert.ok(staged.text.includes("(local $k0 i32)"));
  assert.deepEqual(fused.origins[0], staged.origins[0]);
  assert.equal(fused.origins[1].site.line, 10);
  assert.match((await cmd("expand trap.watt")).error, /trap\.watt:10:5 UNSAFE_FUSION/);
  for (const raw of ["expand --unfused --unfused", "expand bad.watt", "expand leak.watt"])
    assert.ok((await cmd(raw)).error, raw);
  assert.match((await cmd("expand order.watt")).error, /UNSAFE_FUSION/);
  const order = await cmd("expand order.watt --unfused");
  assert.equal(order.passed, true, order.error);
  const delayed = await cmd("expand trap.watt --unfused");
  assert.equal(delayed.passed, true, delayed.error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  await commit(env.DB, owner, { revision: 1, directories: [], files: {
    "order.watt": order.output, "fused.watt": fused.text, "staged.watt": staged.text, "trap.watt": delayed.output }, artifacts: {} });
  for (const name of ["fused", "staged"]) assert.equal((await cmd("run " + name + ".watt", 2)).output, "10");
  assert.equal((await cmd("run order.watt", 2)).output, "112233");
  const failure = await cmd("run trap.watt", 2);
  assert.equal(failure.passed, false);
  assert.match(failure.output, /divide by zero/);
});

test("query checks expanded programs but maps diagnostics onto saved and draft source", async () => {
  const owner = "query-lowering";
  const macros = read("tests/expand-macro.wat.txt", "utf8");
  const pipeline = read("examples/source/pipeline.watt", "utf8");
  await commit(env.DB, owner, { revision: 0, directories: [], files: { "main.watt": macros }, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  async function query(stdin, raw = "query") {
    const reply = await post({ action: "shell", raw, current: "main.watt", revision: 1,
      dirty: stdin !== undefined, stdin }, owner);
    assert.equal(reply.passed, true, reply.error);
    return JSON.parse(reply.output);
  }
  const saved = await query();
  assert.deepEqual(saved.diagnostics, []);
  assert.equal(saved.revision, await digest(macros));
  assert.deepEqual(saved.symbols.map(s => s.name), ["main"]);
  for (const raw of ["query", "query new.watt --stdin"]) {
    const draft = await query(pipeline, raw);
    assert.equal(draft.revision, await digest(pipeline));
    assert.deepEqual(draft.diagnostics, []);
    const broken = macros.replace("i32.add", "bad.op");
    const error = (await query(broken, raw)).diagnostics[0];
    assert.equal(error.code, "INVALID_SOURCE");
    assert.equal(error.span.line, 7);
    assert.equal(error.span.column, 37);
    assert.equal(error.related[0], raw === "query" ? "main.watt" : "new.watt");
    assert.equal(error.related[1].line, 5);
  }
  const original = macros.replace("i32.const 39", "bad.op");
  const error = (await query(original)).diagnostics[0];
  assert.equal(error.span.start, Buffer.from(original).indexOf("bad.op"));
  assert.equal(error.related, undefined);
  const unsafe = pipeline.replace("i32.mul", "i32.div_s");
  const failure = (await query(unsafe)).diagnostics[0];
  assert.match(failure.message, /UNSAFE_FUSION/);
  assert.equal(failure.span.start, Buffer.from(unsafe).indexOf("(pipeline"));
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

test("query prepares only transitive imports inside the source grant", async () => {
  const owner = "query-imports";
  const files = JSON.parse(read("tests/query-imports.json", "utf8"));
  const pipeline = read("examples/source/pipeline.watt", "utf8");
  const path = "src/main.watt";
  files["src/pipeline.watt"] = pipeline;
  const directories = ["src", "src/lib"];
  await commit(env.DB, owner, { revision: 0, directories, files, artifacts: {} });
  async function inspect(stdin, revision = 1, raw = "query --root src") {
    const reply = await post({ action: "shell", raw, current: path, revision, dirty: stdin !== undefined, stdin }, owner);
    assert.equal(reply.passed, true, reply.error);
    return JSON.parse(reply.output);
  }
  const expand = (raw, revision = 1) => post({ action: "shell", raw, current: path, revision }, owner);
  const before = await snapshot(env.DB, owner);
  assert.deepEqual((await inspect()).diagnostics, []);
  const plain = await expand("expand --root src");
  assert.equal(plain.passed, true, plain.error);
  assert.equal(plain.output, files[path]);
  const staged = await expand("expand src/lib/bridge.watt --root src --unfused --json");
  assert.equal(staged.passed, true, staged.error);
  const report = JSON.parse(staged.output);
  assert.match(report.text, /__watt_/);
  assert.ok(report.origins.length);
  assert.ok((await expand("expand src/lib/bridge.watt --root src/lib")).error);
  const draft = files[path].replace("call $get", "($id (call $get))")
    .replace("(func (export", "(macro $id (param i32) (result i32) local.get 0) (func (export");
  const view = await inspect(draft);
  assert.deepEqual(view.diagnostics, []);
  assert.equal(view.revision, await digest(draft));
  assert.deepEqual(view.symbols.map(s => s.name), ["get", "main"]);
  for (const bad of ["missing.watt", "/home/src/lib/bridge.watt", "../../unmounted.watt", "lib/bridge.wasm", "main.watt"]) {
    const result = await inspect(files[path].replace("lib/bridge.watt", bad));
    assert.equal(result.diagnostics[0].code, "INVALID_SOURCE");
  }
  const limited = await inspect(undefined, 1, "query --root src/lib src/lib/bridge.watt");
  assert.equal(limited.diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(await snapshot(env.DB, owner), before);
  let revision = 1;
  files["src/pipeline.watt"] = '(module (func (export "main") (result i32) call $missing))';
  await commit(env.DB, owner, { revision, directories, files, artifacts: {} });
  const linked = (await inspect(undefined, ++revision)).diagnostics[0];
  assert.equal(linked.file, path);
  assert.match(linked.message, /src\/pipeline\.watt/);
  assert.deepEqual(linked.span, { line: 2, column: 3, start: 10, end: 11 });
  files["src/ok.watt"] = '(module (func (export "ok")))';
  files[path] = draft.replace("(module\n",
    '(module\n  (macro $unused)\n  (import-source "ok.watt" "ok" (func $ok))\n');
  const at = files[path].lastIndexOf("(import-source");
  for (const broken of [pipeline.replace("i32.mul", "i32.div_s"), "(module"]) {
    files["src/pipeline.watt"] = broken;
    await commit(env.DB, owner, { revision, directories, files, artifacts: {} });
    const error = (await inspect(undefined, ++revision)).diagnostics[0];
    assert.deepEqual(error.span, { line: 4, column: 3, start: at, end: at + 1 });
    assert.equal(error.related, undefined);
    assert.equal(error.code, "INVALID_SOURCE");
    assert.match(error.message, /src\/pipeline\.watt/);
    const rejected = await expand("expand src/main.watt --root src", revision);
    assert.match(rejected.error, /src\/main\.watt:4:3/);
    assert.match(rejected.error, /src\/pipeline\.watt/);
    assert.equal((await snapshot(env.DB, owner)).revision, revision);
  }
});

test("patch previews, compiles and publishes only the requested revision", async () => {
  const owner = "patch-owner";
  const path = "a.watt";
  const source = read("examples/source/docs.watt", "utf8");
  const patch = read("tests/fields.patch.json", "utf8");
  await commit(env.DB, owner, { revision: 0, directories: [], files: { [path]: source }, artifacts: {} });
  await operate(env, owner, "write_source", { path: "edit.patch.json", source: patch, revision: 1 }, modules);
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, current: "edit.patch.json", revision }, owner);
  const before = await snapshot(env.DB, owner);
  const preview = await cmd("patch a.watt edit.patch.json");
  assert.equal(preview.passed, true, preview.error);
  assert.match(preview.output, /code "double\/code\/const\/0"/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const write = "patch --json a.watt edit.patch.json --write";
  const saved = await cmd(write);
  assert.equal(saved.passed, true, saved.error);
  const diff = JSON.parse(saved.output);
  const next = await snapshot(env.DB, owner);
  assert.equal(next.revision, 3);
  assert.equal(next.files[path], source.replace("Twice the price in cents.", "Triple λ 🍕.")
    .replace("expect 1500", "expect 2250").replace("const 2", "const 3"));
  assert.equal(diff.next, await digest(next.files[path]));
  assert.equal(diff.revision, await digest(source));
  assert.equal(saved.open, path);
  assert.ok((await cmd(write, 3)).error);
  assert.deepEqual(await snapshot(env.DB, owner), next);
  let revision = 3;
  for (const bad of ["1.5", "2 drop", ""]) {
    const request = JSON.parse(patch);
    request.edits[2].value = bad;
    await commit(env.DB, owner, { ...before, revision, files: { [path]: source, "edit.patch.json": JSON.stringify(request) } });
    const disk = await snapshot(env.DB, owner);
    assert.ok((await cmd(write, ++revision)).error);
    assert.deepEqual(await snapshot(env.DB, owner), disk);
  }
});

test("the WATT field session bridges the trusted editor fixture to patch-plan", () => {
  // This direct instantiation is confined to the checked-in test fixture.
  // Never run an uploaded editor this way in the Worker.
  const source = read("examples/source/main.wat", "utf8");
  const files = { "main.wat": source };
  const query = executeWasi(modules.source, ["source.wasm", "query", "main.wat"], files, "");
  const snapshot = JSON.parse(query.output);
  const fields = snapshot.symbols.flatMap(symbol => symbol.fields);
  const session = new WebAssembly.Instance(modules.editor).exports;
  const bytes = new Uint8Array(session.memory.buffer);
  const utf8 = new TextEncoder();
  const text = (start, size) => new TextDecoder("utf8", { fatal: true }).decode(bytes.slice(start, start + size));
  for (const field of fields) {
    const id = utf8.encode(field.id);
    const value = utf8.encode(field.value);
    bytes.set(id, 65536);
    bytes.set(value, 131072);
    session.define(id.length, value.length);
  }
  const code = compile(modules.compiler, { "edit.watt": read("examples/source/edit.watt", "utf8") }, "edit.watt");
  const tool = new WebAssembly.Instance(new WebAssembly.Module(code), {
    watt_source_v1: {
      find(ptr, size) {
        bytes.set(new Uint8Array(tool.exports.memory.buffer, ptr, size), 65536);
        return session.find(size);
      },
      read(handle, ptr, capacity) {
        const size = session.read(handle, capacity);
        new Uint8Array(tool.exports.memory.buffer, ptr, size).set(bytes.subarray(131072, 131072 + size));
        return size;
      },
      replace(handle, ptr, size) {
        bytes.set(new Uint8Array(tool.exports.memory.buffer, ptr, size), 131072);
        session.replace(handle, size);
      },
      release: session.release,
    },
  });
  tool.exports.edit();
  assert.throws(() => session.read(1, 1), WebAssembly.RuntimeError);
  assert.equal(session.finish(), 1);
  const word = p => new DataView(bytes.buffer).getUint32(p, true);
  const slot = word(2048);
  const edit = {
    id: text(slot + 12, word(slot + 4)),
    old: text(word(slot) - word(slot + 8), word(slot + 8)),
    value: text(word(2052), word(2056)),
  };
  assert.deepEqual(edit, { id: "main/code/const/1", old: "2", value: "3" });
  const request = JSON.stringify({ revision: snapshot.revision, edits: [edit] });
  const plan = executeWasi(modules.source, ["source.wasm", "patch-plan", "main.wat", "edit.patch.json"],
    { ...files, "edit.patch.json": request }, "");
  assert.equal(JSON.parse(plan.output.split("\n")[0]), source.replace("const 2", "const 3"));
  assert.throws(() => session.replace(1, 1), WebAssembly.RuntimeError);
  const other = new WebAssembly.Instance(modules.editor).exports;
  assert.throws(() => other.read(1, 1), WebAssembly.RuntimeError);
  assert.throws(() => other.finish(), WebAssembly.RuntimeError);
});

test("tool isolates editors and publishes checked edits only on request", async () => {
  const owner = "field-editor";
  const source = read("examples/source/main.wat", "utf8");
  const editor = read("examples/source/edit.watt", "utf8");
  const build = text => encode(compile(modules.compiler, { "edit.watt": text }, "edit.watt"));
  await commit(env.DB, owner, { revision: 0, directories: [], files: { "main.wat": source }, artifacts: {
    "edit.wasm": build(editor),
    "loop.wasm": build(editor.replace("(call $release (local.get $field))", "(loop br 0)")),
    "bad.wasm": build(editor.replaceAll("watt_source_v1", "denied")),
  } });
  const cmd = raw => post({ action: "shell", raw, current: "main.wat", revision: 1 }, owner);
  const before = await snapshot(env.DB, owner);
  for (const program of ["loop", "bad"]) {
    assert.ok((await cmd("tool " + program + ".wasm main.wat --write")).error);
  }
  const preview = await cmd("tool edit.wasm main.wat");
  assert.equal(preview.passed, true, preview.error);
  assert.match(preview.output, /main\/code\/const\/1/);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const saved = await cmd("tool edit.wasm main.wat --write --json");
  assert.equal(saved.passed, true, saved.error);
  assert.equal(JSON.parse(saved.output).revision, await digest(source));
  assert.equal((await snapshot(env.DB, owner)).files["main.wat"], source.replace("const 2", "const 3"));
});

test("tool selects both operands on a named image or directory and preserves the parent", async () => {
  const owner = "named-editor";
  const source = read("examples/source/main.wat", "utf8");
  const editor = read("examples/source/edit.watt", "utf8");
  const program = encode(compile(modules.compiler, { "edit.watt": editor }, "edit.watt"));
  await commit(env.DB, owner, { revision: 0, directories: [], files: { "main.wat": source },
    artifacts: { "edit.wasm": program } });
  let revision = 1;
  const cmd = raw => post({ action: "shell", raw, revision }, owner);
  for (const root of ["image", "tree"]) {
    const create = await cmd("disk create " + (root === "tree" ? "--dir " : "") + root + " main.wat edit.wasm");
    assert.equal(create.revision, ++revision, create.error);
    const before = await snapshot(env.DB, owner);
    const preview = await cmd("tool --disk " + root + " edit.wasm main.wat");
    assert.equal(preview.passed, true, preview.error);
    assert.deepEqual(await snapshot(env.DB, owner), before);
    const write = "tool edit.wasm /home/main.wat --write --disk " + root;
    const saved = await cmd(write);
    assert.equal(saved.revision, ++revision, saved.error);
    assert.equal((await cmd("disk cat " + root + " main.wat")).output, source.replace("const 2", "const 3"));
    const after = await snapshot(env.DB, owner);
    assert.equal(after.files["main.wat"], source);
    assert.ok((await cmd(write)).error);
    assert.ok((await cmd("tool --disk " + root + " edit.wasm ../main.wat --write")).error);
    assert.deepEqual(await snapshot(env.DB, owner), after);
  }
});

test("field editors resolve selectors once against the original source and reject ambiguous matches", async () => {
  const owner = "selector-editor";
  const source = read("examples/source/main.wat", "utf8");
  const expr = "(i32.add (i32.const 1) (i32.const 2))";
  const key = '(select (export "main") (descendant (op i32.add)) (operand 1) (where (op i32.const) (value 2)))';
  const editor = read("examples/source/edit.watt", "utf8")
    .replace("main/code/const/1", JSON.stringify(key).slice(1, -1))
    .replace("const 17", "const " + key.length).replaceAll("const 32", "const 128");
  const program = encode(compile(modules.compiler, { "select.watt": editor }, "select.watt"));
  await commit(env.DB, owner, { revision: 0, directories: [], files: {
    "main.wat": source,
    "missing.wat": source.replace("i32.add", "i32.sub"),
    "ambiguous.wat": source.replace(expr, "(i32.mul " + expr + " " + expr + ")"),
  }, artifacts: { "select.wasm": program } });
  const cmd = path => post({ action: "shell", raw: "tool select.wasm " + path + " --write", revision: 1 }, owner);
  const before = await snapshot(env.DB, owner);
  for (const path of ["missing.wat", "ambiguous.wat"]) assert.ok((await cmd(path)).error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  const saved = await cmd("main.wat");
  assert.equal(saved.passed, true, saved.error);
  assert.equal((await snapshot(env.DB, owner)).files["main.wat"], source.replace("const 2", "const 3"));
});

function lspFrame(value) {
  const body = JSON.stringify(value);
  return "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body;
}

function lspReplies(result) {
  let wire = Buffer.from(result.output);
  const replies = [];
  while (wire.length) {
    const split = wire.indexOf("\r\n\r\n");
    assert.ok(split > 0);
    const n = Number(wire.subarray(0, split).toString().split(": ")[1]);
    replies.push(JSON.parse(wire.subarray(split + 4, split + 4 + n)));
    wire = wire.subarray(split + 4 + n);
  }
  return replies;
}

test("lsp replays framed messages without persisting documents", async () => {
  const owner = "lsp-client";
  const requests = JSON.parse(read("tests/lsp.json", "utf8"));
  const frame = lspFrame;
  const cmd = (stdin, revision = 0) => post({ action: "shell", raw: "lsp", revision, stdin }, owner);
  const before = await snapshot(env.DB, owner);
  const result = await cmd(requests.map(frame).join(""));
  assert.equal(result.passed, true, result.error);
  const parse = lspReplies;
  const replies = parse(result);
  for (const i of [2, 21]) assert.equal(replies[i].params.diagnostics[0].message, "unclosed parenthesis");
  for (const i of [3, 22]) assert.equal(replies[i].error.message, "unclosed parenthesis");
  assert.equal(replies[7].result[0].range.start.character, 15);
  assert.equal(replies[9].result.file, "untitled:λ");
  assert.match(replies[15].result.contents.value, /^a .*Target[.]/s);
  assert.deepEqual(replies[15].result, replies[16].result);
  assert.match(replies[17].result.contents.value, /^b /);
  assert.equal(replies[18].result, null);
  assert.equal(replies[22].error.code, -32602);
  assert.match(replies[24].result.text, /i32.const 3/);
  assert.equal(replies[25].error.code, -32602);
  assert.equal(replies[25].error.message, "STALE_REVISION");
  assert.equal(replies[26].result.revision, replies[24].result.diff.revision);
  assert.equal(replies[27].params.diagnostics[0].code, "INVALID_SOURCE");
  assert.equal(replies[28].error.code, -32602);
  assert.equal(replies[28].error.message, "invalid or unsupported WAT");
  const index = requests.findIndex(request => request.id === 20);
  const invalid = structuredClone(requests[index]);
  invalid.params.patch.edits[0].id = "missing";
  const attempts = [requests[0], requests[index - 1], invalid, requests[index]];
  const retry = parse(await cmd(attempts.map(frame).join("")));
  assert.equal(retry[2].error.message, "patch rejected");
  assert.deepEqual(retry[3], replies[24]);
  assert.equal(replies[29].params.diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(replies.slice(78, 85).map(reply => reply.error.message), [
    "missing method", "missing version", "missing text", "missing changes",
    "empty changes", "missing version", "expected a full document",
  ]);
  assert.equal(replies[86].result[0].name, "winner");
  assert.equal(replies[77].params.diagnostics[0].relatedInformation[0].location.uri, 'untitled:related\u0001"λ');
  assert.equal(replies[29].params.diagnostics[0].relatedInformation[0].location.uri, "untitled:preview");
  assert.deepEqual(replies[30].params.diagnostics, []);
  for (const i of [31, 35]) {
    const [diagnostic] = replies[i].params.diagnostics;
    assert.equal(diagnostic.code, "INVALID_SOURCE");
    assert.equal(diagnostic.message, "duplicate macro near byte 35");
    assert.deepEqual(diagnostic.range, {
      start: {line: 0, character: 33}, end: {line: 0, character: 34},
    });
  }
  assert.deepEqual(replies[41].params.diagnostics, []);
  for (const i of [42, 43]) assert.equal(replies[i].params.diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(replies[33].params.diagnostics, []);
  assert.deepEqual(replies[34].result.diagnostics, []);
  for (const i of [36, 38]) assert.equal(replies[i].result.diagnostics[0].code, "INVALID_SOURCE");
  assert.deepEqual(replies[44].params.diagnostics.map(item => item.code).sort(),
    ["REDUNDANT_ADD_ZERO", "UNUSED_LOCAL"]);
  assert.deepEqual(replies[45].params.diagnostics, []);
  for (const [i, message, line, character] of [
    [27, "unknown operator or unexpected token near byte 43", 0, 43],
    [29, "unknown operator or unexpected token near byte 61", 0, 61],
    [42, "invalid workspace import path", 0, 8],
    [43, "import cycle: cycle.watt", 0, 8],
    [46, "source unavailable: missing.watt", 2, 2],
    [47, "import cycle: cycle.watt", 0, 8],
    [48, "invalid workspace import path", 0, 8],
    [49, "invalid workspace import path", 0, 8],
    [87, "TYPE_MISMATCH: buffer.watt: compiler: $axis argument 2 expected $Y, got $X near byte 124", 1, 50],
  ]) {
    const [diagnostic] = replies[i].params.diagnostics;
    assert.equal(diagnostic.message, message);
    assert.deepEqual(diagnostic.range.start, {line, character});
  }
  assert.equal(replies[88].result.diagnostics[0].span.start, 124);
  assert.deepEqual(replies[89].params.diagnostics, []);
  for (const i of [55, 57]) assert.equal(replies[i].error.message, "stale document version");
  assert.equal(replies[59].error.message, "expected a full document");
  assert.equal(replies[58].result[0].name, "two");
  assert.deepEqual(replies[60].result, replies[58].result);
  assert.deepEqual(replies[61].params.diagnostics, []);
  assert.match(replies[63].result.text, /i32.const 3/);
  assert.equal(replies[64].result.revision, replies[63].result.diff.revision);
  assert.deepEqual(replies[67].params.diagnostics, []);
  assert.equal(replies[68].params.diagnostics[0].message, "peer/util.watt: duplicate macro near byte 26");
  assert.deepEqual(replies[72].result[0].range.start, { line: 0, character: 15 });
  assert.deepEqual(replies[74].result[0].range.start, { line: 1, character: 9 });
  assert.deepEqual(replies[76].result.contents, {
    kind: "plaintext",
    value: 'echo [("v", "i32"), ("", "f64")] -> ["i32", "i64"]\nFirst "quoted" line.\nInput.\nOutput.\nNext λ.',
  });
  assert.equal(replies[70].id, "λ\"\n\0");
  assert.deepEqual(replies[70].result.diagnostics, []);
  const [problem] = replies[36].result.diagnostics;
  assert.equal(problem.file, "file:///home/src/main.watt");
  assert.equal(problem.message, "lib/math.watt: duplicate macro near byte 35");
  assert.equal(problem.span.start, 10);
  assert.equal(replies.at(-1).error.code, -32600);
  assert.match((await cmd(frame(requests[2]))).output, /document not open/);
  assert.ok((await cmd(frame(requests.at(-1)))).error);
  const rawFrame = body => "Content-Length: " + Buffer.byteLength(body) + "\r\n\r\n" + body;
  const unusual = parse(await cmd([
    String.raw`{"method":"exit","m\u0065thod":"textDocument/didOpen","params":{"textDocument":{"uri":"a","text":"(module (func $picked))","version":1}}}`,
    String.raw`{"id":"\ud834\udd1e","method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"b"}},"params":{"textDoc\u0075ment":{"uri":"a"}},"extra":[true,-1.2e+3,{"method":"exit"}]}`,
    String.raw`{"id":2,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"a"},"textDocument":{}}}`,
    String.raw`{"method":"textDocument/did\u004fpen","params":{"textDocument":{"uri":"test:\ud834\udd1e\u0000","version":-9223372036854775808,"text":"(module\n (; \u03bb\u20ac ;) (func $first))"}}}`,
    String.raw`{"id":3,"method":"textDocument/didChange","params":{"textDocument":{"uri":"test:𝄞\u0000","version":9223372036854775808},"contentChanges":[{"text":"("}]}}`,
    String.raw`{"method":"textDocument/didChange","params":{"textDocument":{"uri":"test:𝄞\u0000","version":9223372036854775807},"contentChanges":[{"text":"(module (func $\u0061fter))"}]}}`,
    String.raw`{"id":4,"method":"textDocument/documentSymbol","params":{"textDocument":{"uri":"test:\ud834\udd1e\u0000"}}}`,
    String.raw`{"id":5,"method":"textDocument/hover","params":{"textDocument":{"uri":"test:𝄞\u0000"},"position":{"line":18446744073709551616,"character":0}}}`,
  ].map(rawFrame).join("")));
  assert.equal(unusual[1].id, "𝄞");
  assert.equal(unusual[1].result[0].name, "picked");
  assert.equal(unusual[2].error.message, "document not open");
  assert.equal(unusual[4].error.message, "missing version");
  assert.equal(unusual[6].result[0].name, "after");
  assert.equal(unusual[7].error.message, "missing line");
  for (const bad of [String.raw`{"ignored":"\ud800"}`, '{"ignored":[1,]}', '{"ignored":01}']) {
    assert.ok((await cmd(rawFrame(bad))).error);
  }
  const key = "untitled:".padEnd(65535, "x") + "λ";
  const wide = parse(await cmd([
    {method:"textDocument/didOpen", params:{textDocument:{uri:key, version:1, text:"(module (func $retained))"}}},
    {id:1, method:"textDocument/documentSymbol", params:{textDocument:{uri:key.replace("λ", "μ")}}},
    {id:2, method:"textDocument/documentSymbol", params:{textDocument:{uri:key}}},
  ].map(frame).join("")));
  assert.equal(wide[1].error.message, "document not open");
  assert.equal(wide[2].result[0].name, "retained");
  const mixed = frame(requests[2]).replace("Content-Length: ", "cONTENT-Length:\t");
  assert.deepEqual(parse(await cmd(mixed.repeat(2))), [replies[1], replies[1]]);
  for (const bad of [
    "Content-Length: 2\r\nCONTENT-LENGTH: 2\r\n\r\n{}",
    "Content-Length: 4294967298\n\n{}",
    "Content-Length: 2\n",
    "Ignored header\nContent-Length: 2\n\n{}",
    "X:" + "a".repeat(8192) + "\nContent-Length: 2\n\n{}",
  ]) assert.ok((await cmd(bad)).error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  await post({ action: "install", entries: [["lib/math.watt", read("examples/link/lib/math.watt", "utf8")]], revision: 0 }, owner);
  const draft = parse(await cmd(requests.map(frame).join(""), 1));
  assert.equal(draft[38].result.diagnostics[0].code, "INVALID_SOURCE");
  await post({ action: "install", entries: [["src/main.watt", "invalid"]], revision: 1 }, owner);
  const saved = await snapshot(env.DB, owner);
  const linked = parse(await cmd(requests.map(frame).join(""), 2));
  assert.equal(linked[36].result.diagnostics[0].code, "INVALID_SOURCE");
  // Replay the same saved workspace in the native reference. Only editor
  // URIs change. Never normalize messages, offsets or generated identifiers.
  const root = mkdtempSync(resolve(tmpdir(), "studio-lsp-"));
  try {
    const prefix = pathToFileURL(root + "/").href;
    const input = structuredClone(requests);
    for (const request of input) {
      const doc = request.params?.textDocument;
      if (!doc?.uri.startsWith("file:///home/")) continue;
      const name = doc.uri.slice("file:///home/".length);
      assert.ok(name.split("/").every(part => /^[a-zA-Z0-9_-][a-zA-Z0-9._-]*$/.test(part)));
      doc.uri = prefix + name;
      if (doc.text !== undefined) {
        const path = resolve(root, name);
        mkdirSync(dirname(path), {recursive: true});
        writeFileSync(path, doc.text);
      }
    }
    const wire = execFileSync(resolve(process.env.WATT || "target/debug/watt"), ["lsp"], {
      cwd: root, input: input.map(frame).join(""), encoding: "utf8",
    });
    const native = parse({output: wire});
    assert.deepEqual(linked, JSON.parse(JSON.stringify(native).replaceAll(prefix, "file:///home/")));
  } finally {
    rmSync(root, {recursive: true, force: true});
  }
  assert.deepEqual(linked[38].result.diagnostics, []);
  assert.deepEqual(await snapshot(env.DB, owner), saved);
});

test("lsp validates standalone suites and clears repaired diagnostics", async () => {
  const owner = "lsp-suite-client";
  const before = await snapshot(env.DB, owner);
  const uri = "untitled:suite.watt";
  const suite = `(interface $Fuel (func $reserve (param i32) (result i32)))
(test-suite $Ledger
  (target $Fuel)
  (; 12° 🛶 ;) (test $reserve $later (args 23) (expect 18)))
`;
  const requests = [
    { method: "textDocument/didOpen", params: { textDocument: { uri, version: 1, text: suite } } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 2 },
      contentChanges: [{ text: suite.replace("expect 18", "expect 18.5") }],
    } },
    { method: "textDocument/didChange", params: {
      textDocument: { uri, version: 3 },
      contentChanges: [{ text: suite }],
    } },
  ];
  const stdin = requests.map(lspFrame).join("");
  const result = await post({ action: "shell", raw: "lsp", revision: 0, stdin }, owner);
  assert.equal(result.passed, true, result.error);
  const suiteReplies = lspReplies(result);
  assert.deepEqual(suiteReplies[0].params.diagnostics, []);
  const [suiteError] = suiteReplies[1].params.diagnostics;
  assert.equal(suiteError.code, "INVALID_SOURCE");
  assert.equal(suiteError.range.start.line, 3);
  assert.deepEqual(suiteReplies[2].params.diagnostics, []);
  assert.deepEqual(await snapshot(env.DB, owner), before);
});

import { hostPolicy, runtimeExports } from "./site/worker/policy.mjs";
test("case grants belong to one compiler and runtime request", () => {
  for (const raw of ["", "0", "4294967296", "1.5"]) assert.throws(() => hostPolicy(modules, {WATT_TEST_CASES: raw}), /WATT_TEST_CASES/);
  for (const [key, value] of [["WATT_LSP_HEADER_BYTES", "65537"], ["WATT_LSP_BODY_BYTES", "8388609"]])
    assert.throws(() => hostPolicy(modules, {[key]: value}), new RegExp(key));
  const limited = hostPolicy(modules, {WATT_TEST_CASES: "1", WATT_LSP_HEADER_BYTES: "65536", WATT_LSP_BODY_BYTES: "1"});
  const files = {"id.watt": "(module (func (export \"id\") (param i32) (result i32) (test (args 1) (expect 1)) (test (args 2) (expect 2)) local.get 0))"};
  assert.throws(() => compile(limited.compiler, files, "id.watt"), /capacity|limit|test cases/);
  assert.ok(runtimeExports(limited.runtime).memory);
  assert.ok(compile(modules.compiler, files, "id.watt"));
});

test("test exports grow beyond the production namespace without changing production", () => {
  const grant = hostPolicy(modules, {WATT_TEST_CASES: "4608"});
  const cases = Array.from({length: 4608}, (_, i) =>
    `(test $t${i} (args ${i}) (expect ${i}))`).join("\n");
  const source = `(module (func (export "id") (param i32) (result i32) ${cases} local.get 0))`;
  const files = {"large.watt": source};
  const suite = new WebAssembly.Module(compile(grant.compiler, files, "large.watt", true));
  assert.equal(WebAssembly.Module.exports(suite).length, 4608);
  assert.throws(() => compile(modules.compiler, files, "large.watt"), /WATT_TEST_CASES/);
  const tiny = {"large.watt": source.replace(cases, "")};
  assert.deepEqual(compile(grant.compiler, files, "large.watt"), compile(modules.compiler, tiny, "large.watt"));
  const maximum = hostPolicy(modules, {WATT_TEST_CASES: "4294967295"});
  assert.deepEqual(compile(maximum.compiler, files, "large.watt"), compile(grant.compiler, files, "large.watt"));
});

test("merged reports keep both original source spans under a maximal case grant", () => {
  const files = {
    "main.watt": '(module (func (export "id") (param i32) (result i32)\n  (test $a (args 0) (expect 0)) local.get 0))',
    "extra.watt": ';; λ\r\n(interface $I (func $id (param i32) (result i32)))\r\n(test-suite $T (target $I)\r\n    (test $id (args 1) (expect 1)))',
  };
  const outputs = ["suite.wasm", "module.wasm", "report.json"];
  const run = compiler => executeWasi(compiler, [
    "compiler.wasm", "test", "--emit-wasm", "main.watt", "-o", outputs[0],
    "--module", outputs[1], "--report", outputs[2], "--suite", "extra.watt",
  ], files, "", undefined, {outputs}).writes;
  const writes = run(hostPolicy(modules, {WATT_TEST_CASES: "4294967295"}).compiler);
  assert.deepEqual(writes, run(modules.compiler));
  const {tests} = JSON.parse(new TextDecoder().decode(writes.get("report.json")));
  assert.deepEqual(tests.map(({file, span}) => [file, span.line, span.column, span.start]), [
    ["main.watt", 2, 3, Buffer.from(files["main.watt"]).indexOf("(test $a")],
    ["extra.watt", 4, 5, Buffer.from(files["extra.watt"]).indexOf("(test $id")],
  ]);
});

test("lint counts omitted diagnostics and isolates the next session", async () => {
  const owner = "lint-counts", path = "many.watt";
  const source = "(module\n" + Array.from({length: 60}, (_, i) =>
    `  (func (export "f${i}") (result i32) i32.const 0)`).join("\n") + ")";
  assert.equal((await post({ action: "write_source", path, source, revision: 0 }, owner)).revision, 1);
  const run = options => post({action: "shell", raw: "lint many.watt --style --source-only " + options, revision: 1}, owner);
  const text = await run("");
  assert.match(text.output, /Omitted 20 of 120 diagnostics/);
  try {
    env.WATT_LINT_DIAGNOSTICS = "1";
    const limited = await run("--strict --json");
    assert.equal(limited.passed, false, limited.error);
    const report = JSON.parse(limited.output);
    assert.equal(report.diagnostics.length, 1);
    assert.equal(report.diagnostics[0].code, "MISSING_DOC");
    assert.equal(report.diagnostics[0].span.column, 3);
    assert.equal(report.omitted, 119);
    env.WATT_LINT_DIAGNOSTICS = "120";
    const full = JSON.parse((await run("--format json")).output);
    assert.equal(full.diagnostics.length, 120);
    assert.equal(full.omitted, 0);
  } finally {
    delete env.WATT_LINT_DIAGNOSTICS;
  }
  assert.equal(JSON.parse((await run("--json")).output).omitted, 20);
  assert.throws(() => hostPolicy(modules, {WATT_LINT_DIAGNOSTICS:"0"}), /WATT_LINT_DIAGNOSTICS/);
});

test("external lint limits keep the implementation and conflicts first", async () => {
  const owner = "lint-order";
  const files = {
    "main.watt": "(module $m\n;; First\n;; @param wrong1 Unknown.\n(func $f (param $x i32) (result i32) local.get $x))",
    "docs.watt": "(module $m\n;; Second\n;; @param wrong2 Unknown.\n;; @param wrong3 Unknown.\n(func $f (param $x i32) (result i32)))",
  };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  const read = async () => JSON.parse((await post({
    action: "shell", raw: "lint main.watt --external docs.watt --json", revision: 1,
  }, owner)).output);
  const {diagnostics} = await read();
  assert.deepEqual(diagnostics.map(d => d.code),
    ["UNKNOWN_DOC_PARAM", "DOC_CONFLICT", "UNKNOWN_DOC_PARAM", "UNKNOWN_DOC_PARAM"]);
  try {
    for (const limit of [1, 2, 3]) {
      env.WATT_LINT_DIAGNOSTICS = String(limit);
      const report = await read();
      assert.deepEqual(report.diagnostics, diagnostics.slice(0, limit));
      assert.equal(report.omitted, diagnostics.length - limit);
    }
  } finally {
    delete env.WATT_LINT_DIAGNOSTICS;
  }
});

test("JSON lint retains a failed compiler report without requiring strict mode", async () => {
  const owner = "lint-invalid";
  const files = {"invalid.watt": "(module (func $broken (result i32) f32.const 0))"};
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  for (const flags of ["--json", "--strict --format json"]) {
    const result = await post({action: "shell", raw: "lint invalid.watt " + flags, revision: 1}, owner);
    assert.equal(result.passed, false, result.error);
    const report = JSON.parse(result.output);
    assert.equal(report.symbols[0].name, "broken");
    assert.equal(report.diagnostics[0].code, "INVALID_SOURCE");
    assert.equal(report.diagnostics[0].span.line, 1);
  }
  assert.deepEqual((await snapshot(env.DB, owner)).files, files);
});

test("architecture preview binds the profile, selected files and saved revision", async () => {
  const key = "sk-" + "synthetic-".repeat(4);
  const act = (action, params) => post({ action, ...params }, "reviewer");
  await act("configure", { key, accepted: true });
  const a = "a.watt", b = "b.watt";
  await act("write_source", { path: a, revision: 0,
    source: '(module (import-source "other.watt" "value" (func $v (result i32))))\n' });
  await act("write_source", { path: b, revision: 1, source: "(module (func $check))\n" });
  const raw = "review --architecture a.watt b.watt --json";
  const command = await act("shell", { raw, revision: 2 });
  assert.deepEqual(command.intent, ["architecture", a + "\n" + b, "", ""]);
  const opts = agentArgs("architecture", command.intent.slice(1), file => file);
  assert.throws(() => agentArgs("architecture", ["a\nb", "", "42"], file => file));
  const review = params => act("architecture", { ...opts, revision: 2, ...params });
  const original = globalThis.fetch;
  let calls = 0;
  try {
    globalThis.fetch = async (_, options) => {
      calls++;
      const { instructions, input } = JSON.parse(options.body);
      assert.match(instructions, /review/i);
      assert.deepEqual(JSON.parse(input).sources.map(([path]) => path), [a, b]);
      return Response.json({ status: "completed", output: [{ type: "message", role: "assistant",
        content: [{ type: "output_text", text: calls === 1 ? '{"findings":[]}' : '{"findings":[{}]}' }] }] });
    };
    const preview = JSON.parse((await review()).output);
    const approve = preview.revision;
    assert.equal(preview.omitted[1].dependency, "other.watt");
    assert((await review({ approve, path: b, use: [a] })).error);
    assert((await review({ approve, revision: 1 })).error);
    assert((await review({ approve, use: [a] })).error);
    assert.equal(calls, 0);
    assert.deepEqual(JSON.parse((await review({ approve })).output).findings, []);
    assert((await review({ approve })).error);
    assert.equal(calls, 2);
    await act("configure", { key: key + "new", accepted: true });
    assert((await review({ approve })).error);
    const fresh = JSON.parse((await review()).output).revision;
    assert.notEqual(fresh, approve);
    assert((await review({ approve: fresh })).error);
    assert.match((await review({ approve: fresh })).error, /limit reached/);
    assert.equal(calls, 3);
    assert.equal((await act("workspace")).revision, 2);
  } finally {
    globalThis.fetch = original;
  }
});

test("unfinished local indices cannot hide unused bindings in a draft", async () => {
  const owner = "draft-indices";
  const source = `(module
    (func (local $hidden i32) local.get 0x drop local.get 0_ drop local.get 0x_0 drop)
    (func (local $used i32) local.get 0x0_0 drop))`;
  await post({ action: "write_source", path: "draft.watt", source, revision: 0 }, owner);
  const raw = "lint draft.watt --style --source-only";
  const { output } = await post({ action: "shell", raw, revision: 1 }, owner);
  assert.match(output, /Unused local \$hidden/);
  assert.doesNotMatch(output, /Unused local \$used/);
});

test("the bundled WATT index preserves scalar binding identity across files", async () => {
  const { copies } = await import("../tests/lint-fixtures.cjs").then(m => m.default);
  const rows = Object.entries(copies).flatMap(([path, text]) => {
    const { output } = executeWasi(modules.source,
      ["source.wasm", "index-entry", path, "duplicates", ""], { [path]: text }, "", null, { outputs: [] });
    const report = JSON.parse(output);
    assert.equal(report.skipped, 0);
    return report.functions;
  });
  assert.deepEqual(rows.map(row => row.symbol), ["$score", "$again", "$weight", "$variant"]);
  for (const row of rows) assert.deepEqual(row.shape, rows[0].shape);
  assert.deepEqual(rows.map(row => row.values), [["3"], ["3"], ["3"], ["5"]]);
});

test("duplicate regions distinguish shadowed labels and preserve literal boundaries", () => {
  const input = `(module
    (func $a (block $x (loop $x (br $x))))
    (func $b (block (loop (br 0x0_0))))
    (func $c (block (loop (br 1))))
    (func $d (block (br $missing)))
    (func $e i32.const 2 drop (block i32.const 3 drop) (block i32.const 3 drop)))`;
  const { output } = executeWasi(modules.source,
    ["source.wasm", "index-entry", "input", "duplicates", ""], { input }, "", null, { outputs: [] });
  const { functions, skipped } = JSON.parse(output);
  assert.equal(skipped, 1);
  const [a, b, c, e] = functions;
  assert.equal(a.blocks.length, 1);
  assert.deepEqual(a.blocks[0].shape, b.blocks[0].shape);
  assert.notDeepEqual(a.blocks[0].shape, c.blocks[0].shape);
  assert.deepEqual(e.blocks.map(block => block.values), [["3"], ["3"]]);
  assert.notEqual(e.blocks[0].span.start, e.blocks[1].span.start);
});

test("the compiler names missing functions and globals in the original file", () => {
  const path = "src/main.watt";
  for (const [instruction, kind] of [
    ["call $absent", "function"],
    ["(call $id (call $absent))", "function"],
    ["global.get $absent", "global"],
  ]) {
    const source = `(module ;; λ
      (distinct $Tick i32)
      (func $id (param i32) (result i32) local.get 0)
      (func $sample (result i32) ${instruction}))`;
    const at = Buffer.byteLength(source.slice(0, source.indexOf("$absent")));
    assert.throws(() => compile(modules.compiler, { [path]: source }, path), error =>
      error.message.includes(path + ": compiler: unknown " + kind + " $absent near byte " + at));
  }
  const bad = "(module (func call 1))";
  assert.throws(() => compile(modules.compiler, { [path]: bad }, path), /invalid or unsupported/);
  const dependency = '(module (func (export "value") (result i32) call $missing))';
  const main = '(module (import-source "lib.watt" "value" (func $v (result i32))))';
  assert.throws(() => compile(modules.compiler, { [path]: main, "src/lib.watt": dependency }, path),
    /lib\.watt: compiler: unknown function \$missing near byte \d+\n.*main\.watt: compiler:/);
});

test("duplicate keys keep globals, memory and nominal types local to the selected file", () => {
  for (const kind of ["state", "types"]) {
    const source = read("tests/duplicate-" + kind + ".txt", "utf8");
    const rows = ["a.watt", "b.watt"].map(path => {
      const { output } = executeWasi(modules.source,
        ["source.wasm", "index-entry", path, "duplicates", ""], { [path]: source }, "", null, { outputs: [] });
      const { functions, skipped } = JSON.parse(output);
      assert.equal(skipped, 0);
      assert.deepEqual(functions[0].shape, functions[1].shape);
      for (const other of functions.slice(kind === "state" ? 3 : 2))
        assert.notDeepEqual(functions[0].shape, other.shape);
      return functions;
    });
    assert.notDeepEqual(rows[0][0].shape, rows[1][0].shape);
  }
});

test("the Studio lint command compares only selected saved files in the current folder", async () => {
  const { copies, blocks } = await import("../tests/lint-fixtures.cjs").then(m => m.default);
  const files = { ...copies, ...blocks };
  const names = Object.keys(files).sort();
  const act = (action, params = {}) => post({ action, ...params }, "duplicate-review");
  const entries = names.map(name => ["pkg/" + name, files[name]]);
  entries.push(["pkg/extra.watt", copies["first.watt"]], ["pkg/broken.watt", "(module"]);
  assert.equal((await act("install", { revision: 0, entries })).revision, 1);
  const before = await act("workspace");
  const cmd = raw => act("shell", { raw, cwd: "pkg", revision: 1 });
  const result = await cmd("watt lint --duplicates " + names.join(" ") + " --json");
  assert.equal(result.passed, true, result.error);
  const { revision, groups } = JSON.parse(result.output);
  const hash = createHash("sha256");
  for (const name of names) {
    for (const part of [name, files[name]]) {
      const length = Buffer.alloc(8);
      length.writeBigUInt64LE(BigInt(Buffer.byteLength(part)));
      hash.update(length).update(part);
    }
  }
  assert.equal(revision, hash.digest("hex"));
  assert.deepEqual(groups.map(g => [g.kind, g.unit, g.occurrences.length]), [
    ["exact", "function", 3], ["parameterizable", "function", 4], ["exact", "block", 2],
  ]);
  assert.equal((await cmd("lint --json --duplicates " + names.toReversed().join(" "))).output, result.output);
  for (const second of ["first.watt", "second.watt@pin", "missing.watt", "broken.watt"])
    assert((await cmd("lint --duplicates first.watt " + second + " --json")).error);
  assert.deepEqual(await act("workspace"), before);
});

test("duplicate analysis shares only linked functions from the selected snapshot", async () => {
  const act = (action, params = {}) => post({ action, ...params }, "duplicate-bindings");
  const caller = name => `(module (import-source "lib.watt" "${name}" (func $get (result i32)))
    (func $${name} (result i32) call $get i32.const 2 i32.add))`;
  const entries = [
    ["pkg/a.watt", caller("price")], ["pkg/b.watt", caller("alias")],
    ["pkg/c.watt", caller("different")],
    ["pkg/lib.watt", `(module (import-source "leaf.watt" "value" (func $read (result i32)))
      (func $f (export "price") (result i32) call $read)
      (export "alias" (func $f))
      (func (export "different") (result i32) i32.const 4))`],
    ["pkg/leaf.watt", '(module (func (export "value") (result i32) i32.const 5))'],
  ];
  assert.equal((await act("install", { revision: 0, entries })).revision, 1);
  const before = await act("workspace");
  const compare = async extra => {
    const raw = "lint --duplicates --json a.watt b.watt c.watt lib.watt" + extra;
    const result = await act("shell", { raw, cwd: "pkg", revision: 1 });
    assert.equal(result.passed, true, result.error);
    return JSON.parse(result.output).groups;
  };
  assert.deepEqual(await compare(""), []);
  const groups = await compare(" leaf.watt");
  assert.deepEqual(groups.map(g => [g.kind, g.occurrences.map(o => o.path)]),
    [["exact", ["a.watt", "b.watt"]], ["parameterizable", ["leaf.watt", "lib.watt"]]]);
  assert.deepEqual(await act("workspace"), before);
});

test("private inline tests point to the test and name only the enclosing function", () => {
  const path = "src/main.watt";
  const source = '(module\r\n;; µs\r\n(func $rise (result i32) (test $one (args) (expect 1)) i32.const 1))';
  for (const [text, name] of [[source, " $rise"], [source.replace("$rise ", ""), ""]]) {
    const offset = Buffer.byteLength(text.slice(0, text.indexOf("(test")));
    const diagnostic = path + ": compiler: test requires an exported function" + name + " near byte " + offset;
    assert.throws(() => compile(modules.compiler, { [path]: text }, path),
      error => error.message.includes(diagnostic) && !error.message.includes("$one"));
  }
  const main = '(module (import-source "lib.watt" "value" (func $get (result i32))))';
  const lib = source.slice(0, -1) + ' (func (export "value") (result i32) i32.const 2))';
  assert.throws(() => compile(modules.compiler, { [path]: main, "src/lib.watt": lib }, path),
    /lib\.watt: compiler: test requires an exported function \$rise near byte \d+\n.*main\.watt: compiler:/);
  const exported = source.slice(0, -1) + ' (export "rise" (func $rise)))';
  assert(WebAssembly.validate(compile(modules.compiler, { [path]: exported }, path)));
});

test("explain grants use encoded bytes and remain scoped to one request", async () => {
  const owner = "explain-grant";
  const path = "demo.watt";
  await post({ action: "write_source", path, source: "(module)", revision: 0 }, owner);
  const sent = [];
  const send = async text => { sent.push(text); return "Answer"; };
  const question = 'λ"\\'.repeat(1500);
  const explain = (limit, extra = "") => author(env.DB, owner, {
    action: "explain", path, question: question + extra, revision: 1,
  }, hostPolicy(modules, { WATT_EXPLAIN_BYTES: limit }), send);
  await explain("16384");
  const size = Buffer.byteLength(sent[0]);
  assert(size > 8192);
  await assert.rejects(explain(String(size), "a"), new RegExp(`need at least ${size+1} bytes, allowed ${size} bytes`));
  await assert.rejects(explain(undefined), /allowed 8192 bytes/);
  await explain(String(size));
  assert.deepEqual(sent, [sent[0], sent[0]]);
  assert.throws(() => hostPolicy(modules, { WATT_EXPLAIN_BYTES: "4294967296" }), /WATT_EXPLAIN_BYTES/);
});

test("explain checks reply bytes before trimming and never prints rejected text", async () => {
  const owner = "explain-reply";
  const path = "demo.watt";
  await post({ action: "write_source", path, source: "(module)", revision: 0 }, owner);
  const reply = "λ".repeat(16384);
  const explain = (limit, text) => author(env.DB, owner, {
    action: "explain", path, revision: 1,
  }, hostPolicy(modules, { WATT_EXPLAIN_REPLY_BYTES: limit }), async () => text);
  assert.equal((await explain(undefined, reply)).output, reply);
  await assert.rejects(explain(undefined, reply + " "), {
    message: "WATT_EXPLAIN_REPLY_BYTES: received 32769 bytes, allowed 32768 bytes.",
  });
  assert.equal((await explain("32769", reply + "!")).output, reply + "!");
  assert.throws(() => hostPolicy(modules, { WATT_EXPLAIN_REPLY_BYTES: "0" }), /WATT_EXPLAIN_REPLY_BYTES/);
});

test("the selector grows past 16 MiB only for encoded output and refreshes WASI views", () => {
  const input = "x" + "\t".repeat(2400000);
  const select = bytes => executeWasi(
    hostPolicy(modules, { WATT_EXPLAIN_BYTES: String(bytes) }).source,
    ["source.wasm", "explain", "input", "", "question"],
    { input, question: "Why?" }, "",
  ).output;
  const frame = select(0xffffffff);
  assert(frame.startsWith("1-1\n"));
  const prompt = frame.slice(4);
  const size = Buffer.byteLength(prompt);
  assert(size + input.length > (16 << 20));
  const data = JSON.parse(prompt.slice(prompt.indexOf("{")));
  assert.equal(data.question, "Why?");
  assert(data.snippet === input);
  assert.throws(() => select(size - 1), new RegExp(`need at least ${size} bytes, allowed ${size - 1} bytes`));
});

test("explain reads just the requested lines across UTF-8 and CRLF boundaries", () => {
  const select = (input, range, question = "", limit = 512) => {
    const { output } = executeWasi(
      hostPolicy(modules, { WATT_EXPLAIN_BYTES: String(limit) }).source,
      ["source.wasm", "explain", "input", range, "question"],
      { input, question }, "",
    );
    return JSON.parse(output.slice(output.indexOf("{")));
  };
  const page = 65536;
  const tail = "private".repeat(700000);
  assert.deepEqual(select("x\n" + tail, "1"), { question: "", first: 1, snippet: "x" });
  const prefix = "p".repeat(65 * page - 3);
  assert.deepEqual(select(prefix + "\nxλ\r\nend\nprivate", "2-3", "Why?"),
    { question: "Why?", first: 2, snippet: "xλ\r\nend" });
  assert.equal(select("p".repeat(page - 3) + "\nx\r\nend", "2").snippet, "x\r");
  assert.deepEqual(select("before\nchosen\rafter\nprivate", "2", "Q\rkeep"),
    { question: "Q\rkeep", first: 2, snippet: "chosen" });
  assert.equal(select("p".repeat(page - 3) + "\nx\rend", "2").snippet, "x");
  assert.equal(select("\n".repeat(4194305) + "last", "4194306").snippet, "last");
  assert.throws(() => select("x", "4294967296"), /Invalid source line/);
  assert.throws(() => select("x", "", tail), /question: WATT_EXPLAIN_BYTES.*allowed 512 bytes/);
  assert.throws(() => select(tail, ""), /source: WATT_EXPLAIN_BYTES.*allowed 512 bytes/);
});

test("direct calls diagnose the producing operand in folded and stack syntax", () => {
  const path = "axis.watt";
  const prefix = "(module\r\n;; λ\r\n(distinct $X i32) (distinct $Y i32) " +
    "(func $axis (param $X $Y)) (func $pair (result $X $X) " +
    "i32.const 1 wrap $X i32.const 2 wrap $X) (func ";
  const build = body => compile(modules.compiler, { [path]: prefix + body + "))" }, path);
  for (const [body, position, index, expected, actual] of [
    ["(call $axis (wrap $Y (i32.const 1)) (wrap $Y (i32.const 2)))", "wrap", 1, "$X", "$Y"],
    ["i32.const 1 wrap $X i32.const 2 call $axis", "i32.const 2", 2, "$Y", "i32"],
    ["call $pair call $axis", "call $pair", 2, "$Y", "$X"],
  ]) {
    const byte = Buffer.byteLength(prefix + body.slice(0, body.indexOf(position)));
    const message = `TYPE_MISMATCH: axis.watt: compiler: $axis argument ${index} expected ${expected}, got ${actual} near byte ${byte}`;
    assert.throws(() => build(body), error => error.message.includes(message));
  }
  assert.deepEqual(build("i32.const 1 wrap $X i32.const 2 wrap $Y call $axis"),
    build("(call $axis (wrap $X (i32.const 1)) (wrap $Y (i32.const 2)))"));
  assert(WebAssembly.validate(build("unreachable call $axis")));
});

function countedDatabase(reads) {
  return {
    ...env.DB,
    prepare(sql) {
      const prepared = env.DB.prepare(sql);
      return { bind(...args) {
        const statement = prepared.bind(...args);
        return { ...statement, all() {
          const result = statement.all();
          for (const row of result.results) if (row.body !== undefined) reads.push([row.path, Buffer.byteLength(row.body)]);
          return result;
        }};
      }};
    },
  };
}

test("compiler closure resolves canceled directories and reads only the editor buffer dependencies", async () => {
  const owner = "compiler-closure-buffer";
  const main = "demo/src/main.watt", lib = "demo/lib/math.watt";
  const library = read("examples/link/lib/math.watt", "utf8");
  const source = read("examples/link/src/main.watt", "utf8")
    .replace("../lib/math.watt", "../absent/../lib/math.watt");
  const files = { [main]: "(module)", [lib]: library, "lib/math.watt": library };
  await commit(env.DB, owner, { revision: 0, directories: ["demo", "demo/lib", "demo/src", "lib"], files });
  const reads = [];
  const DB = countedDatabase(reads);
  const disk = await snapshot(DB, owner, []);
  const closure = await projectSources(disk, modules, [main], "demo", source);
  assert.deepEqual({ ...closure }, { [main]: source, [lib]: library });
  assert.deepEqual(reads.splice(0), [["s/" + lib, Buffer.byteLength(library)]]);
  assert.equal(disk.files[main], null);
  const outside = source.replace("../absent/../lib/math.watt", "../../lib/math.watt");
  const confined = await projectSources(disk, modules, [main], "demo", outside);
  assert.deepEqual({ ...confined }, { [main]: outside });
  // If dependency discovery traps, only the replacement entry may reach
  // the compiler. Never substitute the disk's full source set.
  const failed = new WebAssembly.Module(compile(modules.compiler, {
    "main.watt": '(module (func (export "_start") unreachable))',
  }, "main.watt"));
  const stopped = await projectSources(disk, { source: failed }, [main], "demo", source);
  assert.deepEqual({ ...stopped }, { [main]: source });
  assert.equal(disk.files[main], null);
  assert.deepEqual(reads, []);
});

test("versioned payloads load only requested sources and reject stale batches", async () => {
  const owner = "lazy-workspace";
  const main = "src/main.watt", lib = "lib/math.watt";
  const files = {
    [main]: read("examples/link/" + main, "utf8"),
    [lib]: read("examples/link/" + lib, "utf8"),
    "main.watt": "(module)\n",
    "cold.watt": "(module)" + " ".repeat(1 << 20),
  };
  await commit(env.DB, owner, { revision: 0, directories: ["lib", "src"], files, artifacts: { "cold.wasm": "A".repeat(262144) } });
  const reads = [];
  const DB = countedDatabase(reads);
  const run = (name, args) => operate({ DB }, owner, name, args, modules);
  assert.equal((await run("list_files", {})).paths.length, 4);
  assert.deepEqual(reads, []);
  for (let i = 0; i < 2; i++) {
    assert.equal((await run("read_source", {path:"main.watt"})).source, "(module)\n");
    assert.deepEqual(reads.splice(0), [["s/main.watt", 9]]);
  }
  assert.equal((await run("test", {path:main})).passed, true);
  assert.deepEqual(reads.splice(0).map(([name]) => name), ["s/" + main, "s/" + lib]);
  const { shell } = await import("./site/worker/shell.mjs");
  const cmd = raw => shell({DB}, owner, {raw, revision:1}, modules);
  assert.match((await cmd("ls")).output, /cold.watt/);
  assert.deepEqual(reads, []);
  assert.equal((await cmd("cat main.watt")).output, "(module)\n");
  assert.deepEqual(reads.splice(0), [["s/main.watt", 9]]);
  assert.match((await cmd("test " + main)).output, /PASS/);
  assert.deepEqual(reads.splice(0).map(([name]) => name), ["s/" + main, "s/" + lib]);
  const stale = await snapshot(DB, owner, []);
  assert.equal((await run("write_source", {path:"other.watt", revision:1, source:"(module)"})).revision, 2);
  assert.deepEqual(reads, []);
  stale.files["other.watt"] = "stale";
  await assert.rejects(commit(DB, owner, stale), /Disk changed/);
  assert.equal((await run("read_source", {path:"other.watt"})).source, "(module)");
  assert.equal((await snapshot(DB, owner)).files["cold.watt"], files["cold.watt"]);
  await assert.rejects(commit(DB, "wrong-owner", stale), /Disk changed/);
  reads.length = 0;
  const built = await shell({DB}, owner, {raw: "build " + main + " result.wasm", revision:2}, modules);
  assert.equal(built.revision, 3);
  assert.deepEqual(reads.splice(0).map(([name]) => name), ["s/" + main, "s/" + lib]);
  const saved = await snapshot(DB, owner);
  assert.equal(saved.artifacts["cold.wasm"].length, 262144);
  assert.ok(saved.artifacts["result.wasm"].length > 0);
  assert.equal((await run("delete_source", {path:"other.watt", revision:3})).revision, 4);
  reads.length = 0;
  let revision = 4;
  const observed = {};
  async function measure(raw, expected, reject = false) {
    const reply = shell({DB}, owner, {raw, revision}, modules);
    if (reject) await assert.rejects(reply);
    else revision = (await reply).revision;
    const rows = reads.splice(0);
    observed[raw] = rows.reduce((sum, [, bytes]) => sum + bytes, 0);
    assert.deepEqual(rows.map(([key]) => key).sort(), expected.sort(), raw);
  }
  for (const raw of ["pwd", "cd src", "help", "open main.watt", "mkdir tmp", "rmdir tmp"])
    await measure(raw, []);
  for (const raw of ["query", "review", "doc", "lint", "fmt"])
    await measure(raw + " main.watt", ["s/main.watt"]);
  await measure("run result.wasm", ["a/result.wasm"]);
  await measure("build src/main.watt out.wasm --root src", ["s/" + main], true);
  await measure("build src/main.watt result.wasm", ["s/" + main, "s/" + lib]);
  const next = await snapshot(DB, owner);
  next.artifacts["same-size.wasm"] = "A".repeat(next.artifacts["result.wasm"].length);
  next.files["src/top.watt"] = files[main].replace("../lib/math.watt", "main.watt");
  revision = (await commit(DB, owner, next)).revision;
  reads.length = 0;
  await measure("build src/top.watt out.wasm --root src", ["s/src/top.watt", "s/" + main], true);
  await measure("build src/main.watt fresh.wasm", ["s/" + main, "s/" + lib]);
  await run("delete_source", {path:"fresh.wasm", revision});
  assert.deepEqual(reads, []);
  const after = await snapshot(DB, owner);
  assert.equal(after.artifacts["result.wasm"], saved.artifacts["result.wasm"]);
  assert.equal(after.artifacts["same-size.wasm"], next.artifacts["same-size.wasm"]);
  assert.equal(after.artifacts["fresh.wasm"], undefined);
  if (process.env.WATT_IO_TRACE) console.log(observed);
});

test("focused workspace and artifact downloads stay on one owner and revision", async () => {
  const owner = "focused";
  const bytes = "A".repeat(100);
  await commit(env.DB, owner, {
    revision: 0, directories: [], files: {"first.watt":"a","next.watt":"b"},
    artifacts: {"a.wasm":bytes,"b.wasm":bytes},
  });
  const first = await post({action:"workspace", focus:"absent.watt"}, owner);
  assert.deepEqual(first.files, {"first.watt":"a","next.watt":null});
  assert.equal(first.artifacts["a.wasm"], null);
  const request = {action:"download", path:"b.wasm", revision:1};
  assert.equal((await post(request,owner)).bytes, bytes);
  assert.equal((await post({...request,path:"a.wasm"},owner)).bytes,bytes);
  assert.ok((await post(request,owner+"2")).error);
  assert.ok((await post({...request,revision:0},owner)).error);
  assert.equal((await post({action:"workspace", focus:"main.watt"},owner+"2")).revision,0);
  db.prepare("INSERT INTO disks(owner,revision,files) VALUES(?,1,?)").run(owner+"3",
    JSON.stringify({files:{},directories:[],artifacts:{"b.wasm":bytes}}));
  assert.equal((await post(request, owner+"3")).bytes,bytes);
});

test("a failed first save retains legacy data and the next save migrates atomically", async () => {
  const owner = "legacy-retry";
  const original = JSON.stringify({ files: { "main.watt": "(module)" }, directories: [] });
  db.prepare("INSERT INTO disks VALUES(?,1,?)").run(owner, original);
  const disk = await snapshot(env.DB, owner, []);
  disk.files["bad.watt"] = '(module (import-source "../outside.watt" "f" (func $f)))';
  db.exec(`CREATE TRIGGER reject_part BEFORE INSERT ON disk_parts
    WHEN NEW.path='s/bad.watt' BEGIN SELECT RAISE(ABORT, 'disk full'); END`);
  try {
    await assert.rejects(commit(env.DB, owner, disk), /disk full/);
  } finally {
    db.exec("DROP TRIGGER reject_part");
  }
  assert.equal(db.prepare("SELECT files FROM disks WHERE owner=?").get(owner).files, original);
  assert.equal(db.prepare("SELECT count(*) AS n FROM disk_parts WHERE owner=?").get(owner).n, 0);
  assert.equal((await commit(env.DB, owner, disk)).revision, 2);
  assert.deepEqual(storedDisk(owner).files, disk.files);
  await assert.rejects(operate(env, owner, "build", {path:"bad.watt"}, modules));
});

test("pinned commands load only the active roles and selected inputs", async () => {
  const owner = "selective-tools";
  const { shell } = await import("./site/worker/shell.mjs");
  const roles = ["shell", "source", "compiler", "tools"];
  const files = Object.fromEntries(roles.map(role =>
    ["dev/" + role + ".watt", read("bootstrap/" + role + ".watt", "utf8")]));
  files["main.watt"] = "(module)\n";
  files["cold.watt"] = "(module)" + " ".repeat(1 << 18);
  await commit(env.DB, owner, { revision: 0, directories: ["dev"], files, artifacts: { "cold.wasm": "A".repeat(262144) } });
  const reads = [];
  const DB = countedDatabase(reads);
  let { revision } = await operate({ DB }, owner, "set_toolset", { revision: 1, folder: "dev" }, modules);
  const names = () => reads.splice(0).map(([name]) => name).sort();
  assert.deepEqual(names(), roles.map(role => "s/dev/" + role + ".watt").sort());
  for (const [raw, keys] of [
    ["pwd", []],
    ["ls", ["t/tools"]],
    ["cat main.watt", ["t/tools", "s/main.watt"]],
    ["review main.watt", ["t/source", "s/main.watt"]],
    ["query main.watt", ["t/source", "t/compiler", "s/main.watt"]],
    ["build main.watt out.wasm", ["t/compiler", "s/main.watt"]],
    ["disk put copy.watt main.watt --dry-run", ["t/tools", "s/main.watt"]],
  ]) {
    const reply = await shell({DB}, owner, {raw, revision}, modules);
    revision = reply.revision;
    assert.deepEqual(names(), ["t/shell", ...keys].sort(), raw);
  }
  await operate({DB}, owner, "check", {path:"main.watt"}, modules);
  assert.deepEqual(names(), ["s/main.watt", "t/compiler"]);
});

test("original split rows upgrade on the next save and preserve aliases and tools", async () => {
  const owner = "split-upgrade";
  const shellBytes = encode(read(dir + "/worker/watt.wasm"));
  const body = JSON.stringify({ folder: "dev", revision: 1, policy: true, shell: shellBytes,
    compilerArtifact: "main.wasm" });
  const wasm = encode(read(dir + "/worker/compiler.wasm"));
  const rows = { tools: body, "s/main.watt": "(module)", "a/main.wasm": JSON.stringify(wasm),
    "a/copy.wasm": JSON.stringify({copyOf:"main.wasm"}) };
  const parts = {};
  for (const [path, value] of Object.entries(rows)) {
    db.prepare("INSERT INTO disk_parts VALUES(?,?,?)").run(owner, path, value);
    parts[path] = Buffer.byteLength(value);
  }
  const head = { layout:2, stamp:"original", parts, directories:[], profile:{folder:"dev",revision:1} };
  db.prepare("INSERT INTO disks VALUES(?,2,?)").run(owner, JSON.stringify(head));
  const { shell } = await import("./site/worker/shell.mjs");
  assert.equal((await shell(env, owner, {raw:"pwd", revision:2}, modules)).output, "/home");
  const { download, loadArtifacts, diskToken } = await import("./site/worker/disk.mjs");
  assert.equal((await download(env.DB, owner, {path:"copy.wasm", revision:2})).bytes, wasm);
  const disk = await snapshot(env.DB, owner, []);
  assert.match(await diskToken(disk), /^[a-f0-9]{64}$/);
  await loadArtifacts(disk, ["copy.wasm"]);
  assert.equal(disk.artifacts["copy.wasm"], wasm);
  delete disk.artifacts["main.wasm"];
  await commit(env.DB, owner, disk);
  const current = await snapshot(env.DB, owner);
  assert.equal(current.artifacts["copy.wasm"], wasm);
  assert.equal(current.toolset.compiler, wasm);
  assert.equal(current.toolset.shell, shellBytes);
  assert.equal(current.files["main.watt"], "(module)");
});

test("source grants reject entries before loading rows or asking for buffers", async () => {
  const { shell } = await import("./site/worker/shell.mjs");
  const owner = "early-root";
  const files = JSON.parse(read("tests/query-imports.json", "utf8"));
  files["src/pipeline.watt"] = read("examples/source/pipeline.watt", "utf8");
  files["cold.watt"] = "(module)" + " ".repeat(524288 - 8);
  files["src2/other.watt"] = "(module)";
  await commit(env.DB, owner, { revision:0, files, directories:["src", "src/lib", "src2"] });
  const reads = [];
  const DB = countedDatabase(reads);
  const cmd = (raw, options = {}) => shell({DB}, owner, {raw, revision:1, ...options}, modules);
  const rows = raw => {
    const data = reads.splice(0);
    if (process.env.WATT_IO_TRACE) console.log(raw, data);
    return data.map(([name]) => name);
  };
  const rejected = [];
  for (const verb of ["query", "expand", "expand --unfused"]) {
    for (const input of ["--root src cold.watt", "--root missing cold.watt", "--root src src2/other.watt",
      "--root ./src src/../cold.watt", "--root src/lib/.. ./cold.watt"]) {
      const raw = verb + " " + input;
      await assert.rejects(cmd(raw), /outside|directory/i);
      rejected.push(...rows(raw));
    }
  }
  assert.deepEqual(rejected, []);
  await assert.rejects(cmd("query --root src cold.watt", {current:"cold.watt", dirty:true}), /outside/i);
  assert.deepEqual(reads, []);
  const path = "src/main.watt";
  const deps = ["s/src/lib/bridge.watt", "s/src/pipeline.watt"];
  for (const raw of ["query --root src/lib/.. src/./main.watt", "expand --root ./src src/main.watt --unfused"]) {
    assert.equal((await cmd(raw)).passed, true);
    assert.deepEqual(rows(raw), ["s/" + path, ...deps]);
  }
  const opts = { current:path, dirty:true, cwd:"src" };
  const raw = "query --root . main.watt";
  assert.deepEqual(await cmd(raw, opts), {buffer:true});
  const reply = await cmd(raw, {...opts, stdin:files[path] + "\n"});
  assert.deepEqual(JSON.parse(reply.output).diagnostics, []);
  assert.deepEqual(rows(raw), deps);
  const stream = "query --stdin --root src " + path;
  const streamed = await cmd(stream, {stdin:files[path]});
  assert.deepEqual(JSON.parse(streamed.output).diagnostics, []);
  assert.deepEqual(rows(stream), deps);
});

test("directory editor reads only mounted operands and reachable imports", async () => {
  const { shell } = await import("./site/worker/shell.mjs");
  const owner = "mounted-io";
  const source = read("examples/source/main.wat", "utf8");
  const editor = read("examples/source/edit.watt", "utf8");
  const program = encode(compile(modules.compiler, { "edit.watt": editor }, "edit.watt"));
  const prefix = "tree/files/";
  const marker = "tree/.watt-disk";
  const files = {
    "main.wat": "(broken parent)",
    [prefix + "main.wat"]: source,
    [prefix + "cold.watt"]: "(module)" + " ".repeat(524288 - 8),
  };
  const artifacts = {
    [marker]: encode(new TextEncoder().encode("WATT files 1\n")),
    [prefix + "edit.wasm"]: program,
    [prefix + "unrelated.wasm"]: "A".repeat(262144),
    "edit.wasm": "invalid",
  };
  await commit(env.DB, owner, { revision:0, files, directories:["tree", "tree/files"], artifacts });
  const reads = [];
  const DB = countedDatabase(reads);
  let revision = 1;
  const cmd = raw => shell({DB}, owner, {raw, revision}, modules);
  function rows(raw) {
    const data = reads.splice(0);
    if (process.env.WATT_IO_TRACE) console.log(raw, data, data.reduce((n, [, bytes]) => n + bytes, 0));
    return data.map(([name]) => name).sort();
  }
  const expected = ["a/" + marker, "s/" + prefix + "main.wat", "a/" + prefix + "edit.wasm"];
  const edit = "tool --disk tree edit.wasm main.wat";
  for (const raw of [edit, edit + " --write"]) {
    const reply = await cmd(raw);
    assert.equal(reply.revision, raw === edit ? 1 : 2);
    revision = reply.revision;
    assert.deepEqual(rows(raw), [...expected].sort());
  }
  const saved = await snapshot(env.DB, owner);
  assert.equal(saved.files[prefix + "main.wat"], source.replace("const 2", "const 3"));
  assert.equal(saved.files["main.wat"], files["main.wat"]);
  for (const operands of ["edit.wasm ../main.wat", "../edit.wasm main.wat", "missing.wasm main.wat",
    "edit.wasm missing.wat", "edit.wasm /outside/main.wat"]) {
    await assert.rejects(cmd("tool --disk tree " + operands));
    assert.deepEqual(rows(operands), ["a/" + marker]);
  }
  saved.directories.push(prefix + "lib", prefix + "app", "lib");
  saved.files[prefix + "app/main.wat"] = source.replace("(module", '(module (import-source "../lib/bridge.watt" "value" (func $get (result i32)))');
  saved.files[prefix + "lib/bridge.watt"] = '(module (import-source "leaf.watt" "one" (func $one (result i32))) (func (export "value") (result i32) call $one))';
  saved.files[prefix + "lib/leaf.watt"] = '(module (func (export "one") (result i32) i32.const 1))';
  saved.files["lib/leaf.watt"] = "(invalid parent)";
  saved.artifacts[prefix + "alias.wasm"] = program;
  revision = (await commit(env.DB, owner, saved)).revision;
  assert.deepEqual(storedDisk(owner).artifacts[prefix + "alias.wasm"], {copyOf:prefix + "edit.wasm"});
  const nested = "tool --disk tree ./alias.wasm /home/app/main.wat";
  for (const raw of [nested, nested + " --write"]) {
    const reply = await cmd(raw);
    assert.equal(reply.revision, raw === nested ? 3 : 4);
    revision = reply.revision;
    assert.deepEqual(rows(raw), ["a/" + marker, "a/" + prefix + "edit.wasm",
      ...["app/main.wat", "lib/bridge.watt", "lib/leaf.watt"].map(name => "s/" + prefix + name)].sort());
  }
  const after = await snapshot(env.DB, owner);
  assert.match(after.files[prefix + "app/main.wat"], /const 3/);
  after.files[prefix + "app/main.wat"] = saved.files[prefix + "app/main.wat"].replace("../lib/bridge.watt", "../../lib/leaf.watt");
  revision = (await commit(env.DB, owner, after)).revision;
  await assert.rejects(cmd(nested + " --write"));
  assert.deepEqual(rows("escaped import"), ["a/" + marker, "a/" + prefix + "edit.wasm", "s/" + prefix + "app/main.wat"].sort());
  assert.equal((await snapshot(env.DB, owner)).revision, revision);
});

test("stable SIMD keeps scalar suite bindings and source positions in Studio", async () => {
  const owner = "vector-bindings";
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  const source = read("tests/simd.watt.txt", "utf8");
  const entries = [
    ["vectors.watt", source],
    ["checks.watt", read("tests/simd-suite.watt.txt", "utf8")],
    ["bad.watt", source.replace("extract_lane 3", "extract_lane 4")],
    ["relaxed.watt", source.replace("i32x4.add", "i8x16.relaxed_swizzle")],
  ];
  await post({ action: "install", entries, revision: 0 }, owner);
  const suite = await cmd("test vectors.watt --suite checks.watt app.wasm tests.wasm", 1);
  assert.equal(suite.passed, true, suite.error);
  assert.equal(suite.output, "PASS test_inc\nPASS test_main\nPASS test_inc@wrap");
  assert.equal((await cmd("run app.wasm")).output, "42");
  const report = JSON.parse((await cmd("profile vectors.watt --no-sampling --json")).output);
  assert.deepEqual(report.results, [42]);
  assert.ok(report.sites.some(site => site.line === 12));
  const before = await post({ action: "workspace" }, owner);
  assert.match((await cmd("build bad.watt app.wasm")).error, /near byte/);
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
  const built = await tool("build", { path: "relaxed.watt" }, owner);
  assert.equal(built.isError, false);
  assert.equal(built.structuredContent.revision, 2);
  assert.ok(WebAssembly.validate(Buffer.from(built.structuredContent.wasm, "base64")));
  const refused = await cmd("run relaxed.watt");
  assert.equal(refused.passed, false);
  assert.match(refused.output, /^Error:.*relaxed SIMD/i);
  assert.deepEqual(await post({ action: "workspace" }, owner), before);
});

test("Studio resolves table 1 for tail transfers and restricts external references", async () => {
  const owner = "reference-tables";
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  const entries = ["transfer", "extern", "dispatch", "imports"].map(
    name => [name + ".wat", read("tests/references/" + name + ".wat", "utf8")]);
  entries.push(["invalid.wat", entries[0][1].replace("return_call_indirect 1", "return_call_indirect 0")]);
  assert.equal((await post({ action: "install", entries, revision: 0 }, owner)).revision, 1);
  const built = await cmd("build transfer.wat saved.wasm", 1);
  assert.equal(built.revision, 2, built.error);
  const before = await snapshot(env.DB, owner);
  for (const file of ["transfer.wat", "extern.wat", "dispatch.wat", "saved.wasm"]) {
    const run = await cmd("run " + file);
    assert.equal(run.output, "42", run.error);
    const report = await cmd("profile " + file + " --no-sampling --json");
    assert.ok(report.output, report.error);
    const profile = JSON.parse(report.output);
    assert.deepEqual(profile.results, [42]);
    assert.equal(profile.growth_bytes, 0);
  }
  for (const [file, name, size] of [["extern.wat", "grow", 2], ["dispatch.wat", "size", 3]]) {
    const result = await cmd(`profile ${file} --invoke ${name} --no-sampling --json`);
    assert.ok(result.output, result.error);
    const report = JSON.parse(result.output);
    assert.deepEqual(report.results, [size]);
    assert.equal(report.growth_bytes, 0);
    assert.ok(report.sites.every(site => site.growth_pages == null));
  }
  for (const [file, reason] of [
    ["saved.wasm --invoke empty", /uninitialized element/],
    ["extern.wat --invoke pick 0 1", /scalar arguments/],
    ["imports.wat", /state/],
  ]) {
    const denied = await cmd("run " + file);
    assert.equal(denied.passed, false, file);
    assert.match(denied.output, reason);
  }
  const rejected = await cmd("build invalid.wat saved.wasm");
  assert.ok(rejected.error);
  assert.deepEqual(await snapshot(env.DB, owner), before);
  assert.equal((await cmd("run saved.wasm")).output, "42");
});

test("strip-custom preserves ordinary section bytes and rejects malformed lengths", () => {
  const module = (...bytes) => Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0, ...bytes);
  const type = [1, 0x84, 0, 1, 0x60, 0, 0];
  assert.deepEqual(stripCustom(modules.runtime, module(0, 1, 0, ...type, 0, 1, 0)), module(...type));
  assert.throws(() => stripCustom(modules.runtime, module(0, 0x80)), /Invalid Wasm compiler output/);
  assert.throws(() => stripCustom(modules.runtime, module(0, 128, 128, 128, 128, 16)), /Invalid Wasm compiler output/);
  assert.throws(() => stripCustom(modules.runtime, module(0, 2, 0)), /Invalid Wasm compiler output/);
});

test("strip-custom checks the compiler result and changes only the requested build", async () => {
  const owner = "strip-custom";
  const source = read("tests/strip-custom.wat.txt", "utf8");
  const files = {
    "src/app.watt": source,
    "src/bad.watt": source.replace('_hint "\\01"', '_hint "\\02"'),
  };
  const tool = read("tests/strip-compiler.wat.txt", "utf8");
  const artifacts = {
    "local.wasm": encode(modules.compilerBytes),
    "bad-tool.wasm": encode(compile(modules.compiler, { "tool.wat": tool }, "tool.wat")),
  };
  await commit(env.DB, owner, { revision: 0, directories: ["src"], files, artifacts });
  let revision = 1;
  const cmd = raw => post({ action: "shell", raw, revision }, owner);
  const full = compile(modules.compiler, files, "src/app.watt");
  const clean = source.replace(/^.*\(@custom.*$/gm, "").replace('(@metadata.code.branch_hint "\\01")', "");
  const plain = compile(modules.compiler, { "src/app.watt": clean }, "src/app.watt");
  assert.ok(full.length > plain.length);
  for (const [raw, bytes] of [
    ["build --strip-custom src/app.watt -o out.wasm", plain],
    ["build src/app.watt full.wasm", full],
    ["--compiler local.wasm build src/app.watt --root src scoped.wasm --strip-custom", plain],
  ]) {
    const saved = await cmd(raw);
    assert.equal(saved.revision, ++revision, saved.error);
    assert.equal(saved.download.wasm, encode(bytes));
    assert.equal(saved.output, "OK · " + bytes.length + " bytes");
  }
  assert.equal((await cmd("run out.wasm")).output, "42");
  assert.equal((await cmd("test src/app.watt")).output, "PASS test_main");
  const before = await snapshot(env.DB, owner);
  for (const [raw, reason] of [
    ["build src/bad.watt out.wasm --strip-custom", /invalid branch hint/],
    ["--compiler bad-tool.wasm build src/app.watt --strip-custom -o out.wasm", /offset 2 at byte 58 is not an instruction boundary/],
    ["build src/app.watt --strip-custom --strip-custom", /usage/],
  ]) {
    const result = await cmd(raw);
    assert.match(result.error, reason, raw);
    assert.deepEqual(await snapshot(env.DB, owner), before);
  }

  // An older compiler may emit a bad hint even for a valid source. A
  // profile must pass the same check as an explicit compiler override.
  const pinned = "strip-pinned";
  const toolset = {
    folder: "bootstrap", revision: 1, paired: true,
    shell: encode(read(dir + "/worker/watt.wasm")),
    compiler: artifacts["bad-tool.wasm"],
  };
  await commit(env.DB, pinned, {
    revision: 0, directories: ["src"], files, toolset,
    artifacts: { "out.wasm": encode(full) },
  });
  const prior = await snapshot(env.DB, pinned);
  const rejected = await post({ action: "shell", raw: "build src/app.watt --strip-custom", revision: 1 }, pinned);
  assert.match(rejected.error, /offset 2 at byte 58 is not an instruction boundary/);
  assert.deepEqual(await snapshot(env.DB, pinned), prior);
});

test("paired source tests keep user policy sections opaque and bind both outputs", async () => {
  const owner = "custom-test-pair";
  const policy = String.raw`(@custom "watt.tests.v1" "{\22effects\22:{},\22traps\22:{},\22samples\22:{},\22minimum\22:100}")`;
  const source = field => [
    "(module",
    "  " + field,
    '  (func (export "main") (result i32)',
    "    (test (args) (expect 42))",
    "    i32.const 42)",
    '  (func (export "unused") (result i32)',
    "    i32.const 13))",
  ].join("\n");
  const opaque = String.raw`(@custom "watt.tests.v1" "\ff")`;
  const files = {
    "lookalike.watt": source(policy),
    "unknown.watt": source(opaque + opaque),
    "strict.watt": source(opaque + "\n  ;; @coverage lines >= 100%"),
  };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  const before = await snapshot(env.DB, owner);
  for (const path of Object.keys(files)) {
    const expected = path === "strict.watt" ? "FAIL coverage 1/2 lines, missing [8]\nPASS test_main" : "PASS test_main";
    for (const coverage of [false, true]) {
      const raw = "test " + path + (coverage ? " --coverage" : "");
      const shell = await post({ action: "shell", raw, revision: 1 }, owner);
      const direct = await operate(env, owner, "test", { path, revision: 1, coverage }, modules);
      const measured = "PASS coverage 1/2 lines, missing [7]\nPASS test_main";
      for (const result of [shell, direct]) {
        assert.equal(result.output, coverage && path !== "strict.watt" ? measured : expected, raw);
        assert.equal(result.passed, path !== "strict.watt");
      }
    }
    assert.deepEqual(await snapshot(env.DB, owner), before);
  }
  const path = "lookalike.watt";
  const pinned = { paired: true, compiler: encode(modules.compilerBytes) };
  const { binary, suite, origin } = buildWithOrigin(modules, pinned, files, path, true);
  const run = (target, cases) => invoke(modules.runtime, target, cases, "", undefined,
    () => assert.fail("production metadata requested coverage"), origin);
  assert.equal(run(binary, suite), "PASS test_main");
  for (const [target, cases] of [[binary.slice(), suite], [binary, suite.slice()]])
    assert.match(run(target, cases), /^Error: Ambiguous watt\.tests\.v1 in target/);
  const next = Uint8Array.from([...modules.compilerBytes, 0, 2, 1, 120]);
  const different = buildWithOrigin(modules, null, files, path, true, next);
  assert.equal(different.origin, undefined);
  assert.match(invoke(modules.runtime, different.binary, different.suite), /^Error: Ambiguous watt\.tests\.v1 in target/);
});

import { checkProfileValues } from "./test-profile-values.mjs";
test("profile transport keeps typed operands and rejects malformed results", () => checkProfileValues(modules));

test("profile arguments preserve numeric bits and both prior reports", async () => {
  const owner = "profile-values";
  const source = read("tests/measurement-args.wat.txt", "utf8");
  await post({ action: "install", entries: [["values.wat", source]], revision: 0 }, owner);
  const cmd = (raw, revision = 3) => post({ action: "shell", raw, revision }, owner);
  const built = await cmd("build values.wat values.wasm", 1);
  assert.ok(built.download, built.error);
  const targets = " --report result.json --pprof result.pb";
  const saved = await cmd("profile values.wat --arg 42 --invoke sum --arg -1 --iterations 2 --json" + targets, 2);
  assert.equal(saved.revision, 3, saved.error);
  const sum = JSON.parse(saved.output);
  assert.equal(sum.format, "watt.profile.v2");
  assert.deepEqual(sum.signature, { params: ["i32", "i32"], results: ["i64"] });
  assert.deepEqual(sum.args, ["0x0000002a", "0xffffffff"]);
  assert.deepEqual(sum.results, [["0x0000000000000029"], ["0x0000000000000029"]]);
  assert.equal(sum.cpu.enabled, true);
  assert.equal(sum.sites[0].file, "values.wat");
  const disk = await snapshot(env.DB, owner);
  assert.deepEqual(JSON.parse(Buffer.from(disk.artifacts["result.json"], "base64").toString("utf8")), sum);
  assert.ok(saved.download.wasm.length);
  assert.equal(disk.artifacts["result.pb"], saved.download.wasm);
  assert.equal(disk.artifacts["values.wasm"], built.download.wasm);

  const run = async options => {
    const reply = await cmd("profile values.wasm --json " + options);
    assert.ok(reply.passed, reply.error);
    const report = JSON.parse(reply.output);
    assert.equal(report.wasm_sha256, sum.wasm_sha256);
    return report;
  };
  const echo = await run("--invoke echo --no-sampling --arg 0x2a --arg 18446744073709551615 " +
    "--arg -0.0 --arg -nan:0x8000000000001 --arg '(v128.const i32x4 1 2 -1 0x03020100)'");
  const bits = ["0x0000002a", "0xffffffffffffffff", "0x80000000", "0xfff8000000000001",
    "0x03020100ffffffff0000000200000001"];
  assert.deepEqual(echo.args, bits);
  assert.deepEqual(echo.results, [bits]);
  assert.equal(echo.cpu.enabled, false);
  const advance = await run("--invoke advance --arg 1 --iterations 2");
  assert.deepEqual(advance.results, [["0x0000000000000001"], ["0x0000000000000002"]]);
  assert.deepEqual((await run("--invoke discard --arg 0 --iterations 2")).results, [[], []]);
  const legacy = await run("--no-sampling");
  assert.deepEqual(legacy.results, [-1]);
  for (const key of ["format", "args", "signature"]) assert.equal(key in legacy, false);
  for (const [options, reason] of [
    ["--invoke sum --arg 42", /expected 2 --arg values, got 1/],
    ["--invoke sum", /expected 2 --arg values, got 0/],
    ["--arg -1", /expected 0 --arg values, got 1/],
    ["--invoke discard --arg 4294967296", /invalid --arg 1/],
    ["--invoke sum --arg 42 --arg '1 2'", /invalid --arg 2/],
  ]) {
    const failed = await cmd("profile values.wasm " + options + targets);
    assert.match(failed.error, reason);
    assert.deepEqual(await snapshot(env.DB, owner), disk);
  }
});

test("local MCP check and build match the shell's saved type diagnostic", async () => {
  const owner = "local-mcp-type-error";
  const studio = data => post(data, owner, "/api/studio", {}, { owner });
  const path = "main.watt";
  const valid = (await snapshot(env.DB, owner)).files[path];
  const source = valid.replace("i32.const 12", "f64.const 13");
  const save = (source, revision) => studio({ action: "write_source", path, source, revision });
  assert.equal((await save(source, 0)).revision, 1);
  const grant = await studio({ action: "connect", label: "Read-only compiler", writable: false });
  const call = async (name, args = { path }) => (await post(
    { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } },
    owner, "/api/mcp", { Authorization: "Bearer " + grant.token }, { owner: null },
  )).result;
  const before = await snapshot(env.DB, owner);
  const diagnostic = "TYPE_MISMATCH: main.watt: compiler: $square argument 1 expected i32, got f64 near byte 306";
  assert.equal((await studio({ action: "shell", raw: "check main.watt", revision: 1 })).error, diagnostic);
  for (const name of ["check", "build"]) {
    assert.deepEqual(await call(name), { isError: true, content: [{ type: "text", text: diagnostic }] });
  }
  // Compiling the same broken file as a replacement tool is a different operation.
  assert.equal((await call("check", { path, compiler: path })).content[0].text, "Wasm execution failed.");
  assert.equal((await tool("build", { path }, owner)).content[0].text, "Wasm execution failed.");
  assert.equal(wasiDiagnostic(new Error(diagnostic), modules.compiler), "");
  assert.throws(() => compile(modules.compiler, { [path]: source }, path), error => {
    assert.equal(wasiDiagnostic(error, modules.source), "");
    assert.equal(wasiDiagnostic(error, modules.compiler), diagnostic);
    return true;
  });
  assert.deepEqual(await snapshot(env.DB, owner), before);
  // A long name can fill the shell's entire display budget. Do not send a partial diagnostic.
  assert.equal((await save(source.replaceAll("$square", "$" + "s".repeat(610)), 1)).revision, 2);
  assert.equal((await call("check")).content[0].text, "Wasm execution failed.");
  assert.equal((await save(valid, 2)).revision, 3);
  assert.equal((await call("check")).structuredContent.passed, true);
  assert.ok((await call("build")).structuredContent.bytes > 0);
  assert.equal((await snapshot(env.DB, owner)).revision, 3);
});

test("Studio binds C0 fixed and mixed benchmark wrappers before invoking any case", async t => {
  const owner = "fixed-bench";
  const temp = mkdtempSync(resolve(tmpdir(), "studio-fixed-"));
  const cli = resolve(process.env.WATT || "target/debug/watt");
  const source = read("tests/measurement-args.wat.txt", "utf8").replace("(module",
    '(module (func (export "id") (param i32) (result i32) local.get 0)');
  const cases = '(interface $Api (func $sum (param i32 i32) (result i64))' +
    '(func $echo (param i32 i64 f32 f64 v128) (result i32 i64 f32 f64 v128))' +
    '(func $advance (param i64) (result i64)) (func $discard (param i32))' +
    '(func $id (param i32) (result i32)))' +
    '(benchmark-suite $B (target $Api)' +
    '(benchmark $sum "signed" (args 42 -1) (expect 41))' +
    '(benchmark $echo "bits" (args -1 -1 -0.0 -nan:0x8000000000001 (v128.const i32x4 1 2 -1 0x03020100))' +
    '(expect -1 -1 -0.0 -nan:0x8000000000001 (v128.const i64x2 0x200000001 0x03020100ffffffff)))' +
    '(benchmark $advance "order" (args 1)) (benchmark $discard "empty" (args 9) (expect))' +
    '(benchmark $id "scalar" (args 4) (expect 4) (range -1 -1)))';
  const build = (text, name) => compile(modules.compiler, { [name]: text }, name);
  function emit(text) {
    writeFileSync(resolve(temp, "suite.watt"), text);
    execFileSync(cli, ["bench", "suite.watt", "--emit-wasm", "-o", "suite.wasm"], { cwd: temp });
    return read(resolve(temp, "suite.wasm"));
  }
  let mixed, sum, empty, warm, wide;
  try {
    mixed = emit(cases);
    sum = emit(read("tests/measurement-bench.wat.txt"));
    wide = emit(read("tests/measurement-bench.wat.txt", "utf8")
      .replace("(args 42 -1) (expect 41)", "(args 0x80000000 -2147483646) (expect -4294967294)"));
    warm = emit('(interface $I (func $advance (param i64) (result i64)))' +
      '(benchmark-suite $B (target $I) (benchmark $advance "warm" (args 1) (expect 1)))');
    empty = emit('(interface $I (func $discard (param i32)))' +
      '(benchmark-suite $B (target $I) (benchmark $discard "zero" (args 1) (expect)))');
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
  const bad = source.replace("(i64.add", "unreachable (i64.add").replaceAll("i64 f32 f64", "i64 i32 f64");
  const artifacts = { "mixed.wasm": encode(mixed), "sum.wasm": encode(sum), "empty.wasm": encode(empty),
    "warm.wasm": encode(warm),
    "forged.wasm": encode(Buffer.concat([mixed, Buffer.from([0, 1, 0])])),
    "wrong.wasm": encode(build(bad, "wrong.wat")), "values.wasm": encode(build(source, "values.wat")) };
  await commit(env.DB, owner, { revision: 0, directories: [], files: {}, artifacts });
  const cmd = (raw, revision = 2) => post({ action: "shell", raw, revision }, owner);
  let clock = 0, stop = Infinity;
  t.mock.method(performance, "now", () => Math.min(++clock, stop));
  const options = " --target values.wasm --iterations 2 --samples 2";
  const mixedRun = "bench mixed.wasm" + options;
  const first = await cmd(mixedRun + " --json --report row.json", 1);
  assert.equal(first.revision, 2, first.error);
  const old = await snapshot(env.DB, owner);
  const report = JSON.parse(first.output);
  assert.equal(Buffer.from(old.artifacts["row.json"], "base64").toString(), first.output);
  assert.equal(report.format, "watt.bench.v2");
  assert.equal(report.environment.generator, "lcg64-v1+fixed-v2");
  assert.equal(report.harness_sha256, createHash("sha256").update(mixed).digest("hex"));
  const [signed, echo, order, zero, scalar] = report.runtime;
  assert.deepEqual(signed.result, ["0x0000000000000029"]);
  const bits = ["0xffffffff", "0xffffffffffffffff", "0x80000000", "0xfff8000000000001",
    "0x03020100ffffffff0000000200000001"];
  assert.deepEqual(echo.result, bits);
  assert.deepEqual(echo.results, [bits, bits, bits, bits]);
  assert.deepEqual(order.result, ["0x0000000000000001"]);
  assert.deepEqual(order.results, [34, 35, 36, 37].map(n => ["0x" + n.toString(16).padStart(16, "0")]));
  assert.deepEqual(zero.results, [[], [], [], []]);
  assert.equal(zero.checksum, 0);
  assert.equal(scalar.result, 4);
  assert.equal(scalar.checksum, -30784);
  assert.equal(scalar.results, undefined);
  const checked = "bench --recheck row.json --max-ns ";
  assert.equal((await cmd(checked + "500001")).passed, true);
  assert.equal((await cmd(checked + "500000 --report prior.json")).passed, false);
  assert.match((await cmd("bench sum.wasm" + options)).output, /signed result=\[0x0000000000000029\]/);
  assert.match((await cmd(mixedRun + " --baseline row.json")).output, /ENVIRONMENT_CHANGED_OR_UNKNOWN/);
  assert.equal((await cmd(mixedRun + " --max-ns 500000 --report row.json")).passed, false);
  for (const [command, error] of [
    ["bench mixed.wasm --target wrong.wasm", /Incompatible benchmark signature/],
    ["bench warm.wasm" + options, /Unexpected benchmark result bits/],
    ["bench forged.wasm" + options, /does not match declarations/],
    ["bench empty.wasm --target values.wasm --iterations 1000000 --samples 1", /report limit/],
    ["bench mixed.wasm --target values.wasm --iterations 100000 --samples 1", /report limit/],
  ]) assert.match((await cmd(command + " --report row.json")).error, error);
  const wrapped = ["bench", "", "mixed.wasm", "values.wasm", "", "4294967297", "1", "42",
    "", "text", "", "", "", "", ""];
  await assert.rejects(benchmark(modules, { files: {} }, wrapped, x => x,
    x => Buffer.from(artifacts[x], "base64")), /Invalid fixed benchmark parameters/);
  // Raw JSON fits the report bound. Its base64 disk representation
  // cannot fit next to these sources even if row.json is replaced.
  const tight = "fixed-bench-quota";
  const fill = ";".repeat(900000);
  await commit(env.DB, tight, { revision: 0, directories: [],
    files: { "one.wat": fill, "two.wat": fill }, artifacts: { ...old.artifacts } });
  const prior = await snapshot(env.DB, tight);
  const atLimit = raw => post({ action: "shell", raw, revision: 1 }, tight);
  const request = "bench sum.wasm --target values.wasm --iterations 8000 --samples 1 --json";
  const stream = await atLimit(request);
  assert.equal(stream.passed, true, stream.error);
  assert.equal(stream.revision, 1);
  assert.ok(Buffer.byteLength(stream.output) < 2000000);
  assert.ok(2 * fill.length + Buffer.from(stream.output).toString("base64").length > 2000000);
  const emitted = JSON.parse(stream.output);
  assert.equal(emitted.format, "watt.bench.v2");
  assert.equal(emitted.runtime[0].results.length, 8000);
  assert.deepEqual(emitted.runtime[0].results.at(-1), signed.result);
  const denied = await atLimit(request + " --report row.json");
  assert.match(denied.error, /Disk limit exceeded/);
  assert.equal(denied.output, undefined);
  assert.deepEqual(await snapshot(env.DB, tight), prior);
  assert.equal(prior.artifacts["row.json"], old.artifacts["row.json"]);

  // 90,000 formatted i64 rows would exceed the JSON budget. A comparison
  // sent only to the terminal still checks each result and the old report.
  const compareText = "bench sum.wasm --target values.wasm --iterations 90000 --samples 1 --baseline row.json";
  const summary = await atLimit(compareText);
  assert.equal(summary.passed, true, summary.error);
  assert.match(summary.output, /signed result=\[0x0000000000000029\] iterations=90000/);
  assert.match(summary.output, /WORKLOAD_CHANGED/);
  assert.match((await atLimit(compareText + " --json")).error, /report limit/);
  assert.deepEqual(await snapshot(env.DB, tight), prior);

  // Six signed i64 results, folded byte-by-byte in little-endian order.
  // Both adjacent checksums round to the same binary64 value. Mutate the
  // raw token only, never reserialize the report through a JS number.
  const precision = "fixed-bench-precision";
  await commit(env.DB, precision, { revision: 0, directories: [], files: {},
    artifacts: { "wide.wasm": encode(wide), "values.wasm": artifacts["values.wasm"] } });
  const wideRun = "bench wide.wasm --target values.wasm --iterations 3 --samples 2";
  const probe = (raw, revision) => post({ action: "shell", raw, revision }, precision);
  const measured = await probe(wideRun + " --json --report row.json", 1);
  assert.equal(measured.revision, 2, measured.error);
  const validRow = await snapshot(env.DB, precision);
  const saved = Buffer.from(validRow.artifacts["row.json"], "base64").toString();
  assert.equal(saved, measured.output);
  const checksum = -6774391780431280396n;
  const token = '"checksum":' + checksum;
  assert.ok(saved.includes(token + ","));
  const exact = text => JSON.parse(text, (key, value, {source}) =>
    key === "checksum" ? BigInt(source) : value).runtime[0];
  const row = exact(saved);
  assert.equal(row.checksum, checksum);
  assert.deepEqual(row.results, Array(6).fill(["0xffffffff00000002"]));
  const corrupted = {};
  for (const [file, delta] of [["lower.json", -1n], ["upper.json", 1n]]) {
    const changed = checksum + delta;
    assert.equal(Number(checksum), Number(changed));
    corrupted[file] = encode(new TextEncoder().encode(saved.replace(token, '"checksum":' + changed)));
  }
  const native = saved.replace('"environment":{', '"environment":{"fuel_per_case":9007199254740993,')
    .replace('"source_build_ns":null', '"source_build_ns":18446744073709551615');
  const nativeRow = encode(new TextEncoder().encode(native));
  await commit(env.DB, precision, {
    ...validRow, artifacts: { ...validRow.artifacts, ...corrupted, "native.json": nativeRow },
  });
  const original = await snapshot(env.DB, precision);
  const nativeChecked = await probe("bench --recheck native.json --max-ns 1000000000 --json", original.revision);
  assert.equal(nativeChecked.passed, true, nativeChecked.error);
  assert.ok(nativeChecked.output.includes('"fuel_per_case":9007199254740993'));
  assert.ok(nativeChecked.output.includes('"source_build_ns":18446744073709551615'));
  for (const command of [file => "bench --recheck " + file + " --max-ns 1000000000",
    file => wideRun + " --baseline " + file]) {
    const ok = await probe(command("row.json") + " --json", original.revision);
    assert.equal(ok.passed, true, ok.error);
    assert.equal(exact(ok.output).checksum, checksum);
    for (const file of Object.keys(corrupted)) {
      const rejected = await probe(command(file) + " --json --report row.json", original.revision);
      assert.match(rejected.error, /Invalid benchmark checksum/);
      assert.equal(rejected.output, undefined);
      assert.deepEqual(await snapshot(env.DB, precision), original);
    }
  }

  // One sample of 26,215 echo calls fills a 1 MiB span (40 bytes/row)
  // and a one-row tail. Let sum and the first echo span advance, then
  // stop on the tail. A later case must not be needed to detect this.
  stop = clock + 4;
  const split = await cmd("bench mixed.wasm --target values.wasm --iterations 26215 --samples 1");
  assert.equal(split.error, "Benchmark clock did not advance.");
  assert.equal(clock - stop, 2);

  // Advance through all four fixed cases. Only the final scalar case
  // has a stopped clock. No threshold is needed to reject that report.
  stop = clock + 2 * report.workload.samples * (report.runtime.length - 1);
  assert.equal((await cmd(mixedRun + " --report row.json")).error, "Benchmark clock did not advance.");
  assert.equal(clock - stop, 2 * report.workload.samples);
  assert.deepEqual(await snapshot(env.DB, owner), old);
  assert.match((await cmd("bench sum.wasm" + options + " --report row.json")).error, /clock did not advance/);
  assert.deepEqual(await snapshot(env.DB, owner), old);

  // Exercise an untrusted shell request directly, without the bundled
  // parser screening the proposed threshold first.
  const inspect = (text, limit = "1") => benchmark(modules,
    { artifacts: { "row.json": encode(new TextEncoder().encode(text)) } },
    ["bench", "", "", "", "", "1000", "7", "42", limit, "json", "", "", "", "row.json", ""],
    x => x);
  for (const limit of ["", "-1", "18446744073709551616", "18446744073710051617"])
    await assert.rejects(inspect(first.output, limit), /Invalid fixed benchmark parameters/);
  assert.equal((await inspect(first.output, "0")).passed, false);
  const largest = await inspect(first.output, "18446744073709551615");
  assert.equal(largest.passed, true);
  assert.match(largest.json, /"max_ns":18446744073709551615/);
  const changed = edit => {
    const data = JSON.parse(first.output, (key, value, {source}) =>
      key === "checksum" ? JSON.rawJSON(source) : value);
    edit(data);
    return inspect(JSON.stringify(data));
  };
  await assert.rejects(changed(r => { r.runtime[2].results.pop(); }), /result count/);
  await assert.rejects(changed(r => { r.runtime[0].results[1][0] = "0x0000000000000028"; }), /result\./);
  await assert.rejects(changed(r => { r.runtime[2].checksum = 0; }), /checksum/);
  await assert.rejects(changed(r => { r.workload.cases[0].args[1] = "0xFFFFffff"; }), /metadata/);
  await assert.rejects(changed(r => { delete r.format; }), /format/);
});

import { checkReportSize } from "./site/worker/benchmark-v2.mjs";
test("Studio's fixed benchmark report allowance counts UTF-8 bytes", () => {
  const full = '"' + "λ".repeat(999999) + '"';
  checkReportSize(full);
  assert.throws(() => checkReportSize(full + " "), /report limit/);
});

import { indexTransferTests } from "./test-index-transfer.mjs";
indexTransferTests({ modules, env, post, dir });

test("only the local host selects a run and a refusal cannot retry on Wasmi", async () => {
  const owner = "local-run-host";
  const path = "answer.watt";
  const files = { [path]: '(module (func (export "main") (result i32) i32.const 42))' };
  const bytes = compile(modules.compiler, files, path);
  await commit(env.DB, owner, {
    revision: 0, directories: [], files, artifacts: { "answer.wasm": encode(bytes) },
  });
  const before = storedDisk(owner);
  const seen = [];
  const denial = { passed: false, errorCode: "host_error", output: "Error: Native execution failed" };
  const local = {
    owner,
    async run(actor, revision, stamp, module) {
      seen.push({ actor, revision, stamp, bytes: encode(module) });
      return denial;
    },
  };
  const action = { action: "shell", raw: "run answer.wasm", revision: 1 };
  const forged = { ...action, run: true, nativeConfig: { enabled: true } };
  assert.deepEqual(await post(forged, owner, "/api/studio", { "X-Watt-Native": "1" }),
    { revision: 1, passed: true, output: "42" });
  // Browser actions outside the shell cannot select the native host.
  for (const dirty of [false, true]) {
    const direct = { action: "run", path, revision: 1, dirty };
    assert.deepEqual(await post(direct, owner, "/api/studio", {}, local),
      { revision: 1, path, output: "42", passed: true });
    assert.equal(seen.length, 0);
  }
  assert.deepEqual(await post(action, owner, "/api/studio", {}, local), { revision: 1, ...denial });
  const call = (args) => post({
    method: "tools/call", id: 1, jsonrpc: "2.0", params: { name: "run", arguments: args },
  }, owner, "/mcp", {}, local);
  assert.equal((await call({ path, call: null })).error.code, -32602);
  const { result } = await call({ path });
  assert.equal(result.isError, true);
  assert.deepEqual(result.structuredContent, { revision: 1, path, ...denial });
  assert.equal(seen.length, 2);
  assert.ok(seen[0].stamp);
  for (const selection of seen)
    assert.deepEqual(selection, { actor: owner, revision: 1, stamp: seen[0].stamp, bytes: encode(bytes) });
  assert.deepEqual(storedDisk(owner), before);
});

test("only the host grants program memory to Studio and MCP runs", async () => {
  const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
  const owner = "memory-grant";
  const path = "grow.wat";
  const files = {
    "grow.wat": '(module (memory 0) (func (export "main") (result i32) i32.const 1 memory.grow))',
  };
  const bytes = compile(modules.compiler, files, "grow.wat");
  await commit(env.DB, owner, {
    revision: 0, files, directories: [], artifacts: { "grow.wasm": encode(bytes) },
  });
  const before = storedDisk(owner);
  assert.throws(() => hostPolicy(modules, { [key]: 65536 }), new RegExp(key));
  const empty = new WebAssembly.Module(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0));
  assert.throws(() => runtimeExports({ module: empty, programMemoryBytes: 65536 }),
    /Runtime does not support WATT_STUDIO_PROGRAM_MEMORY_BYTES/);
  const action = { action: "shell", raw: "run grow.wasm", revision: 1, [key]: "65537" };
  const invalid = await rpc("tools/call", {
    name: "run", arguments: { path, [key]: "65537" },
  }, owner);
  assert.equal(invalid.error.code, -32602);
  async function check(output) {
    const shell = await post(action, owner, "/api/studio", { [key]: "65537" });
    assert.deepEqual(shell, { revision: 1, passed: true, output });
    const run = await tool("run", { path }, owner);
    assert.equal(run.isError, false);
    assert.equal(run.structuredContent.revision, 1);
    assert.equal(run.structuredContent.output, output);
    assert.deepEqual(storedDisk(owner), before);
  }
  assert.equal(Object.hasOwn(env, key), false);
  try {
    for (const limit of [65535, 65536, 65537, 65535]) {
      env[key] = String(limit);
      await check(limit < 65536 ? "-1" : "0");
    }
  } finally {
    delete env[key];
  }
  await check("0");
});

import { memory64Tests } from "./test-memory64.mjs";
memory64Tests({ test, env, post, rpc, tool, commit, storedDisk, encode });

// WATT-064. These modules return the same value independently of the host.
// A shared memory needs an explicit maximum. Atomic instructions are valid on
// private memory too, so checking only the shared memory flag is insufficient.
test("Studio builds shared pages and atomic instructions but declines execution", async () => {
  const owner = "thread-boundary";
  const files = {}, artifacts = {};
  const head = "0061736d010000000105016000017f03020100050401";
  const main = "0101070801046d61696e0000";
  for (const [name, shared, atomic] of [
    ["plain", false, false], ["shared", true, false],
    ["atomic", false, true], ["both", true, true],
  ]) {
    const prefix = atomic ? "i32.atomic." : "i32.";
    files[name + ".wat"] = '(module (memory 1 1' + (shared ? " shared" : "") +
      ') (func (export "main") (result i32) i32.const 0 i32.const 42 ' +
      prefix + "store i32.const 0 " + prefix + "load))\n";
    const body = atomic ? "0a120110004100412afe1702004100fe1002000b" : "0a10010e004100412a36020041002802000b";
    const data = Buffer.from(head + (shared ? "03" : "01") + main + body, "hex");
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(data)).exports.main(), 42);
    artifacts[name + ".wasm"] = encode(data);
  }
  files["invalid.wat"] = files["both.wat"].replace("i32.atomic.store", "i32.atomic.store align=2");
  artifacts["local.wasm"] = encode(modules.compilerBytes);
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
  const snapshot = () => [
    db.prepare("SELECT * FROM disks WHERE owner=?").all(owner),
    db.prepare("SELECT * FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
  ];
  const before = snapshot();
  const shell = async (raw, fields = {}) => {
    const result = await post({ action: "shell", raw, revision: 1, ...fields }, owner);
    assert.deepEqual(snapshot(), before);
    return result;
  };
  const mcp = async path => {
    const result = await tool("run", { path }, owner);
    assert.deepEqual(snapshot(), before);
    return result;
  };
  assert.equal((await shell("run plain.wasm")).output, "42");
  for (const name of ["shared", "atomic", "both"]) {
    const raw = "run " + name + ".wasm";
    const result = await shell(raw);
    assert.equal(result.passed, false);
    assert.equal(result.revision, 1);
    const reason = name === "atomic"
      ? /^Error: threads support is not enabled/
      : /^Error: threads must be enabled for shared memories/;
    assert.match(result.output, reason);
    assert.deepEqual(await shell(raw, { wasmProfile: "threads" }), result);
    const path = name + ".wat";
    const built = (await tool("build", { path }, owner)).structuredContent;
    assert.equal(built.revision, 1);
    assert.equal(built.wasm, encode(compile(modules.compiler, files, path)));
    assert.ok(WebAssembly.validate(Buffer.from(built.wasm, "base64")));
    const declined = await mcp(path);
    assert.equal(declined.isError, true);
    assert.equal(declined.structuredContent.passed, false);
    assert.match(declined.structuredContent.output, reason);
  }
  const rejected = await rpc("tools/call", {
    name: "run", arguments: { path: "plain.wat", wasmProfile: "threads" },
  }, owner);
  assert.equal(rejected.error?.code, -32602);
  assert.deepEqual(snapshot(), before);
  const control = await mcp("plain.wat");
  assert.equal(control.structuredContent.revision, 1);
  assert.equal(control.structuredContent.output, "42");
  assert.equal((await shell("run plain.wasm")).output, "42");
  const failed = await shell("build invalid.wat plain.wasm");
  const at = files["invalid.wat"].indexOf("align=2");
  assert.ok(failed.error.endsWith("invalid.wat: compiler: invalid or unsupported source near byte " + at));

  // The trusted compiler and the interpreted candidate must return the
  // same product. Neither path authorizes its execution.
  let revision = 1;
  for (const raw of ["build both.wat out.wasm", "--compiler local.wasm build both.wat out.wasm --strip-custom"]) {
    const built = await post({ action: "shell", raw, revision }, owner);
    assert.equal(built.revision, ++revision, built.error);
    assert.equal(built.download.wasm, encode(compile(modules.compiler, files, "both.wat")));
    const saved = snapshot();
    const denied = await post({ action: "shell", raw: "run out.wasm", revision }, owner);
    assert.equal(denied.passed, false);
    assert.match(denied.output, /^Error: threads must be enabled for shared memories/);
    assert.deepEqual(snapshot(), saved);
  }
});

test("strip-custom keeps GC, relaxed SIMD and table64 execution checks intact", async () => {
  for (const [fixture, call, reason] of [
    ["gc/tree", "nullable", /^Error: .*gc.*(?:not enabled|must be enabled|requires|enabled)/i],
    ["relaxed-simd/swizzle", "probe", /^Error:.*relaxed SIMD/i],
    ["memory64/table64", "far", /out of bounds table access/],
  ]) {
    const owner = "strip-" + call;
    const source = read("tests/" + fixture + ".wat.txt", "utf8");
    const plain = compile(modules.compiler, { "main.wat": source }, "main.wat");
    const files = { "main.wat": source.replace("(module", '(module (@custom "tag" "payload")') };
    const artifacts = { "local.wasm": encode(modules.compilerBytes) };
    await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
    const full = await tool("build", { path: "main.wat" }, owner);
    assert.equal(full.isError, false);
    assert.ok(full.structuredContent.bytes > plain.length);
    assert.ok(WebAssembly.validate(plain));
    let revision = 1;
    for (const prefix of ["", "--compiler local.wasm "]) {
      const raw = prefix + "build main.wat out.wasm --strip-custom";
      const result = await post({ action: "shell", raw, revision }, owner);
      assert.equal(result.revision, ++revision, result.error);
      assert.equal(result.download.wasm, encode(plain));
    }
    const before = storedDisk(owner);
    const run = await post({ action: "shell", raw: "run --invoke " + call + " out.wasm", revision }, owner);
    assert.equal(run.passed, false);
    assert.match(run.output, reason);
    const mcp = await tool("run", { path: "main.wat", call }, owner);
    assert.equal(mcp.isError, true);
    assert.match(mcp.structuredContent.output, reason);
    assert.deepEqual(storedDisk(owner), before);
  }
});

test("strip-custom accepts maximum shared memory64 on both compiler routes", async () => {
  const owner = "thread-strip-maximum";
  const files = { "max.wat": "(module (memory i64 281474976710656 281474976710656 shared))" };
  const artifacts = { "local.wasm": encode(modules.compilerBytes) };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
  let revision = 1;
  const maximum = compile(modules.compiler, files, "max.wat");
  assert.equal(WebAssembly.validate(maximum), false);
  for (const prefix of ["", "--compiler local.wasm "]) {
    const raw = prefix + "build max.wat out.wasm --strip-custom";
    const built = await post({ action: "shell", raw, revision }, owner);
    assert.equal(built.revision, ++revision, built.error);
    assert.equal(built.download.wasm, encode(maximum));
  }
});

// WATT-067. Run the existing recursive-group reference in V8 first.
// Studio builds the same source, but neither form gets a GC execution grant.
test("ordinary Studio builds recursive GC and refuses execution without changing the disk", async () => {
  const owner = "gc-boundary";
  const source = read(new URL("../tests/gc/tree.wat.txt", import.meta.url), "utf8");
  const tree = Buffer.from(
    "0061736d01000000011c044e025f027f016301005e63000060016e017f60017f017f6000017f0307060203040403030735050576697369740001086e756c6c61626c6500020a77726f6e675f747970650003067369676e6564000408756e7369676e656400050a69060b002000fb1600fb0200000b37010263004129d001fb0000210141002001d000fb080102fb0000210220012001100041016afb0500002002fb0200012000fb0b0110000b0800d06efb1700d10b0800412afb1c10000b08002000fb1cfb1d0b08002000fb1cfb1e0b004b046e616d65010701000472656164022804000100046974656d01030005696e64657801046c6561660204726f6f74040100016e050100016e04110200044e6f646501084368696c6472656e", "hex",
  );
  const ref = new WebAssembly.Instance(new WebAssembly.Module(tree)).exports;
  assert.equal(ref.nullable(), 1);
  assert.equal(ref.visit(0), 42);
  assert.throws(() => ref.visit(2), WebAssembly.RuntimeError);
  const files = {
    "tree.wat": source,
    "plain.wat": '(module (func (export "main") (result i32) i32.const 42))',
  };
  const artifacts = {
    "tree.wasm": encode(tree),
    "plain.wasm": encode(Buffer.from("0061736d010000000105016000017f03020100070801046d61696e00000a06010400412a0b", "hex")),
  };
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
  const snapshot = () => [
    db.prepare("SELECT * FROM disks WHERE owner=?").all(owner),
    db.prepare("SELECT * FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
  ];
  const before = snapshot();
  const shell = async (raw, fields = {}) => {
    const result = await post({ action: "shell", raw, revision: 1, ...fields }, owner);
    assert.deepEqual(snapshot(), before);
    return result;
  };
  assert.equal((await shell("run plain.wasm")).output, "42");
  const command = "run --invoke nullable tree.wasm";
  const raw = await shell(command);
  const forged = await shell(command, { wasmProfile: "gc" });
  const built = await tool("build", { path: "tree.wat" }, owner);
  assert.equal(built.isError, false);
  assert.equal(built.structuredContent.revision, 1);
  assert.ok(WebAssembly.validate(Buffer.from(built.structuredContent.wasm, "base64")));
  assert.deepEqual(snapshot(), before);
  const fromSource = await tool("run", { path: "tree.wat", call: "nullable" }, owner);
  assert.deepEqual(snapshot(), before);
  const unknown = await rpc("tools/call", {
    name: "run", arguments: { path: "plain.wat", wasmProfile: "gc" },
  }, owner);
  assert.deepEqual(snapshot(), before);
  const control = await tool("run", { path: "plain.wat" }, owner);
  assert.deepEqual(snapshot(), before);
  assert.equal((await shell("run plain.wasm")).output, "42");
  assert.equal(control.structuredContent.revision, 1);
  assert.equal(control.structuredContent.output, "42");
  assert.equal(raw.passed, false);
  assert.equal(raw.revision, 1);
  assert.deepEqual(forged, raw);
  assert.match(raw.output, /^Error: .*gc.*(?:not enabled|must be enabled|requires|enabled)/i);
  assert.equal(fromSource.isError, true);
  assert.equal(fromSource.structuredContent.passed, false);
  assert.match(fromSource.structuredContent.output, /^Error: .*gc.*(?:not enabled|must be enabled|requires|enabled)/i);
  assert.equal(unknown.error?.code, -32602);
});
