import { test } from "node:test";
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { readFileSync as read } from "node:fs";
import { digest, allowed } from "./site/worker/access.mjs";
import { serve } from "./site/worker/service.mjs";
import { ask, compile } from "./site/worker/wasm.mjs";
import { seal, requestText } from "./site/worker/settings.mjs";

const dir = process.argv[2] ?? "target/sites/watt-studio";
const modules = Object.fromEntries(
  ["compiler", "runtime", "ask"].map((name) => [
    name,
    new WebAssembly.Module(read(dir + "/worker/" + name + ".wasm")),
  ]),
);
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
const env = {
  WATT_SETTINGS_KEY: "01".repeat(32),
  DB: {
    batch: async (statements) => statements.map((stmt) => stmt.run()),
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
  const response = await serve(req, env, modules);
  if (response.status === 202) return null;
  assert.equal(response.headers.get("cache-control"), "private, no-store");
  return response.json();
}
const rpc = (method, params, user) =>
  post({ jsonrpc: "2.0", id: 1, method, params }, user, "/mcp");
const tool = async (name, args = {}, user) =>
  (await rpc("tools/call", { name, arguments: args }, user)).result;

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
  assert((await post({ source: "x".repeat(400001) })).error);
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
  assert(
    (
      await tool("write_source", {
        path,
        source: "x".repeat(65537),
        revision: 4,
      })
    ).isError,
  );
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

test("atomic user and global quotas, with independent compute and AI windows", async () => {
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
