import { hostPolicy } from "./policy.mjs";
import { shell } from "./shell.mjs";
import { author } from "./agent.mjs";
import { assistant, assistantActions } from "./assistant.mjs";
import { DiskError, maxDiskBytes, operate, snapshot, workspace, download } from "./disk.mjs";
import { reviewSelection, seal, requestText, listModels, changeModel } from "./settings.mjs";
import { allowed, authenticate, issue, digest, grants } from "./access.mjs";
import { dispatch } from "./toolset.mjs";
import { ask, evaluate } from "./wasm.mjs";

const path = { type: "string", description: "Relative .watt or .wat path" };
const compiler = { type: "string", description: "Optional compiler source on this disk for this call only." };
const folder = { type: "string", description: "Directory path relative to /home" };
const revision = {
  type: "integer",
  minimum: 0,
  description: "Current disk revision from list_files or read_source",
};
const toolSchema = ([name, description, properties]) => ({
  name,
  description,
  inputSchema: {
    type: "object",
    properties,
    required: Object.keys(properties).filter((k) => !["call", "compiler", "suite", "coverage", "symbol", "select"].includes(k)),
    additionalProperties: false,
  },
  annotations: {
    readOnlyHint: !properties.revision,
    destructiveHint: name === "write_source" || name === "rmdir",
    openWorldHint: false,
  },
});
const tools = [
  ["list_files", "List files, directories and the current revision of your WATT Studio disk.", {}],
  ["read_source", "Read one WATT source file and the disk revision.", { path }],
  ["review", "Inspect tests, contracts, coverage, benchmarks and dependencies without running the source.", { path }],
  [
    "query",
    "Inspect source symbols and fields without compiling. Optionally select a symbol or a unique constant operand.",
    { path, symbol: { type: "string" }, select: { type: "string" } },
  ],
  [
    "write_source",
    "Create or replace one source file at the expected revision. Read the file before replacing it.",
    { path, revision, source: { type: "string" } },
  ],
  ["build", "Compile source to WebAssembly. Returns a base64 module.", { path, compiler }],
  [
    "test",
    "Run inline WATT tests and an optional independent suite, including numeric results and expected traps. Check passed and output.",
    {
      path, compiler,
      suite: { type: "string", description: "Optional interface and test-suite source path on this disk." },
      coverage: { type: "boolean", description: "Measure executable lines of the entry source." },
    },
  ],
  [
    "run",
    "Call a pure scalar export under a fuel limit. Default is main.",
    {
      path,
      compiler,
      call: { type: "string", description: "Export followed by scalar arguments, e.g. square 9" },
    },
  ],
  ["mkdir", "Create a directory under an existing directory.", { path: folder, revision }],
  ["rmdir", "Remove an empty directory.", { path: folder, revision }],
].map(toolSchema);

// Only the trusted local ingress exposes this existing read-only operation.
const localTools = [
  ...tools,
  toolSchema([
    "check",
    "Validate and compile saved source without running it or saving an artifact.",
    { path, compiler },
  ]),
];

function json(body, status = 200) {
  return Response.json(body, {
    status,
    headers: { "Cache-Control": "private, no-store", "X-Content-Type-Options": "nosniff" },
  });
}
const message = (e) =>
  e instanceof DiskError ? e.message : "Operation failed. Check your settings and try again.";

const capped = () => json({ error: "Request limit reached. Try again later." }, 429);
const compute = (name) => ["build", "check", "run", "test", "repl", "review", "query"].includes(name);
async function mcp(body, env, owner, modules, writable, availableTools, localRun) {
  const { id, method, params } = body;
  const respond = (result) => json({ jsonrpc: "2.0", id, result });
  const fail = (code, message) => json({ jsonrpc: "2.0", id: id ?? null, error: { code, message } });
  if (body.jsonrpc !== "2.0") return fail(-32600, "Invalid request");
  if (method === "initialize")
    return respond({
      protocolVersion: "2025-11-25",
      capabilities: { tools: {} },
      serverInfo: { name: "watt-studio", version: "1.0.0" },
    });
  if (method === "notifications/initialized") return new Response(null, { status: 202 });
  if (method === "ping") return respond({});
  if (method === "server/discover")
    return respond({ supportedVersions: ["2026-07-28"], capabilities: { tools: {} } });
  if (method === "tools/list")
    return respond({ tools: writable ? availableTools : availableTools.filter((t) => t.annotations.readOnlyHint) });
  if (method !== "tools/call") return fail(-32601, "Unknown method");
  if (!owner) return fail(-32001, "Sign in to WATT Studio");
  const tool = availableTools.find((t) => t.name === params?.name);
  const args = params?.arguments ?? {};
  if (tool && !writable && !tool.annotations.readOnlyHint) return fail(-32003, "Read-only connection");
  if (
    !tool ||
    (localRun && tool.name === "run" && args?.call !== undefined && typeof args.call !== "string") ||
    typeof args !== "object" ||
    Array.isArray(args) ||
    Object.keys(args).some((k) => !Object.hasOwn(tool.inputSchema.properties, k)) ||
    tool.inputSchema.required.some((k) => !Object.hasOwn(args, k))
  )
    return fail(-32602, "Invalid tool or arguments");
  try {
    if (!(await allowed(env.DB, owner, compute(tool.name) ? "compute" : "general")))
      return fail(-32029, "Request limit reached");
    const result = await operate(env, owner, tool.name, args, modules, availableTools === localTools, localRun);
    return respond({
      content: [{ type: "text", text: JSON.stringify(result) }],
      structuredContent: result,
      isError: result.passed === false,
    });
  } catch (e) {
    return respond({ content: [{ type: "text", text: message(e) }], isError: true });
  }
}

async function browser(body, env, owner, modules, audience, localRun) {
  const db = env.DB;
  const { action } = body;
  if (assistantActions.includes(action)) return assistant(env, owner, body);
  if (action === "shell") return shell(env, owner, body, modules, localRun);
  if (action === "download") return download(db, owner, body);
  if (action === "workspace") {
    const { revision, files, directories, artifacts = {}, toolset } = typeof body.focus === "string"
      ? await workspace(db, owner, body.focus) : await snapshot(db, owner);
    const row = await db.prepare("SELECT model FROM credentials WHERE owner=?").bind(owner).first();
    return {
      revision,
      files,
      directories,
      artifacts,
      toolset: toolset ? { folder: toolset.folder, revision: toolset.revision } : null,
      connections: await grants(db, owner),
      model: row?.model ?? null,
      ready: /^[a-f0-9]{64}$/i.test(env.WATT_SETTINGS_KEY),
    };
  }
  if (action === "connect") {
    if (typeof body.label !== "string" || !body.label.trim()) throw new DiskError("Name your connection.");
    return issue(db, owner, audience, body.label, body.writable === true);
  }
  if (action === "disconnect") {
    await db.prepare("DELETE FROM grants WHERE owner=? AND id=?").bind(owner, body.id).run();
    return { connected: false };
  }
  if (action === "erase") {
    if (body.confirm !== "ERASE") throw new DiskError("Confirm erasure.");
    await db.batch(
      ["disk_parts", "disks", "credentials", "connections", "grants", "assistant_threads"].map((table) =>
        db.prepare("DELETE FROM " + table + " WHERE owner=?").bind(owner),
      ),
    );
    return { erased: true };
  }
  if (action === "models" || action === "select_model") {
    const row = await db.prepare("SELECT envelope,model FROM credentials WHERE owner=?").bind(owner).first();
    if (action === "models") {
      if (!row && body.key === undefined) throw new DiskError("Enter your OpenAI API key first.");
      if (!(await allowed(db, owner, "catalog"))) throw new DiskError("Model list limit reached. Try later.");
      try {
        return { models: await listModels(env.WATT_SETTINGS_KEY, owner, row, body.key) };
      } catch {
        throw new DiskError(
          "Cannot load models. Check the key and its model list permission, or enter a model ID.",
        );
      }
    }
    if (!row) throw new DiskError("Save your key first.");
    const envelope = await changeModel(env.WATT_SETTINGS_KEY, owner, row, body.model);
    // Never restore a removed or replaced key after a concurrent edit.
    const result = await db
      .prepare("UPDATE credentials SET model=?,envelope=? WHERE owner=? AND envelope=?")
      .bind(body.model, envelope, owner, row.envelope)
      .run();
    if (result.meta.changes !== 1) throw new DiskError("Settings changed. Reload the page.");
    return { configured: true };
  }
  if (action === "configure") {
    if (body.accepted !== true) throw new DiskError("Confirm the optional key storage terms first.");
    const model = body.model ?? "gpt-6.2-sol";
    if (typeof body.key !== "string" || typeof model !== "string")
      throw new DiskError("Enter a key and model ID.");
    const envelope = await seal(env.WATT_SETTINGS_KEY, owner, model, body.key);
    await db
      .prepare(
        "INSERT INTO credentials(owner,envelope,model) VALUES(?,?,?) ON CONFLICT(owner) DO UPDATE SET envelope=excluded.envelope, model=excluded.model",
      )
      .bind(owner, envelope, model)
      .run();
    return { configured: true };
  }
  if (action === "forget") {
    await db.prepare("DELETE FROM credentials WHERE owner=?").bind(owner).run();
    return { configured: false };
  }
  if (action === "repl") {
    // Existing editor tabs expect an unwrapped i32. Pass the entire input
    // as one operand so it cannot enqueue a second shell command.
    if (typeof body.expr !== "string" || /[\0\r\n]/.test(body.expr) || new TextEncoder().encode(body.expr).length > 3500)
      throw new DiskError("Enter a short expression.");
    const { calls } = dispatch(modules, null, ["watt.wasm", "repl", body.expr], "");
    const args = calls[0]?.[1];
    if (args?.[0] !== "eval") throw new DiskError("Expected a numeric expression.");
    const output = evaluate(modules, args[1], args[2]);
    const line = JSON.parse(output);
    return { output: line.kind === "value" && line.type === "i32" ? String(line.value) : output };
  }
  if (["architecture", "ask", "explain", "generate", "optimize"].includes(action)) {
    const settings = await db
      .prepare("SELECT envelope,model FROM credentials WHERE owner=?")
      .bind(owner)
      .first();
    if (!settings || (action === "ask" && (typeof body.question !== "string" || !body.question.trim())))
      throw new DiskError("Configure OpenAI and enter a question.");
    const reserve = async () => {
      if (!(await allowed(db, owner, "ai", Date.now(), env))) throw new DiskError("AI command limit reached. Try later.");
    };
    if (action === "architecture") {
      if (!(await allowed(db, owner, "compute"))) throw new DiskError("Compute limit reached.");
      return reviewSelection(env.WATT_SETTINGS_KEY, owner, settings, body, await snapshot(db, owner, []), modules, reserve);
    }
    if (action === "generate" || action === "optimize")
      return author(db, owner, body, modules, (text) =>
        requestText(env.WATT_SETTINGS_KEY, owner, settings, text), settings.model, async () => {
          const current = await db.prepare("SELECT envelope FROM credentials WHERE owner=?").bind(owner).first();
          if (current?.envelope !== settings.envelope) throw new DiskError("Settings changed. Reload the page.");
          await reserve();
        });
    await reserve();
    if (action !== "ask")
      return author(db, owner, body, modules, (text) =>
        requestText(env.WATT_SETTINGS_KEY, owner, settings, text),
      );
    const output = await ask(modules.ask, body.question, (text) =>
      requestText(env.WATT_SETTINGS_KEY, owner, settings, text),
    );
    return { output };
  }
  // Only the shell checks a browser run for a clean, saved artifact.
  return operate(env, owner, action, body, modules, false);
}

// Verify local isolation, denied capabilities and cancellation through both entry points.
// Sites supplies its authenticated header at the deployed Worker boundary.
// The separate local listener supplies a server-verified identity explicitly.
export async function serve(request, env, modules, localIdentity) {
  const url = new URL(request.url);
  const external = url.pathname === "/api/mcp";
  const agent = external || url.pathname === "/mcp";
  const owner = localIdentity === undefined ? request.headers.get("oai-authenticated-user-id") : localIdentity.owner;
  if (request.method !== "POST") return json({ error: "Use POST." }, 405);
  if (!agent && !owner) return json({ error: localIdentity === undefined ? "Sign in with ChatGPT." : "Sign in to this Studio." }, 401);
  const origin = request.headers.get("origin");
  if (!agent && (request.headers.get("x-watt-studio") !== "1" || origin !== url.origin))
    return json({ error: "Same-origin requests only." }, 403);
  if (agent && origin && origin !== url.origin) return json({ error: "Invalid origin." }, 403);
  if (request.headers.get("sec-fetch-site") === "cross-site") return json({ error: "Invalid origin." }, 403);
  if (request.headers.get("content-type")?.split(";")[0] !== "application/json")
    return json({ error: "Use JSON." }, 415);
  try {
    if (!agent && request.headers.get("x-watt-profile") !== (await digest("profile:" + owner)))
      return json({ error: "Account changed. Reload this page." }, 403);
    modules = hostPolicy(modules, env);
    const audience = url.origin + "/api/mcp";
    const connection = external
      ? await authenticate(env.DB, request.headers.get("authorization"), audience)
      : null;
    if (external && !connection) {
      const response = json({ error: "Missing or expired MCP token." }, 401);
      response.headers.set(
        "WWW-Authenticate",
        localIdentity === undefined
          ? 'Bearer resource_metadata="' + url.origin + '/.well-known/oauth-protected-resource/api/mcp", scope="watt.read"'
          : 'Bearer realm="WATT Studio", scope="watt.read"',
      );
      return response;
    }
    // A source write can fill the disk in one request through either host.
    // Other operations keep their smaller bound after action decoding.
    const requestLimit = 400000;
    const reader = request.body.getReader();
    let size = 0,
      raw = "";
    const decoder = new TextDecoder();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > maxDiskBytes) {
        await reader.cancel();
        return json({ error: "Request too large." }, 413);
      }
      raw += decoder.decode(value, { stream: true });
    }
    const body = JSON.parse(raw + decoder.decode());
    const writesFiles = agent
      ? body.method === "tools/call" && body.params?.name === "write_source"
      : body.action === "install" || body.action === "write_source";
    if (size > requestLimit && !writesFiles) return json({ error: "Request too large." }, 413);
    if (agent)
      return await mcp(
        body,
        env,
        external ? connection.owner : owner,
        modules,
        !external || connection.writable === 1,
        localIdentity === undefined ? tools : localTools,
        localIdentity?.run,
      );
    if (
      !["forget", "disconnect", "erase"].includes(body.action) &&
      !(await allowed(
        env.DB,
        owner,
        compute(body.action) || (body.action === "set_toolset" && body.folder !== null)
          ? "compute"
          : "general",
      ))
    )
      return capped();
    return json(await browser(body, env, owner, modules, audience, localIdentity?.run));
  } catch (e) {
    return json({ error: message(e) }, 400);
  }
}
