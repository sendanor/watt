// Check exception compilation and denied execution using Node 24, WABT and an existing Studio stage.
// WATT=/absolute/watt node --no-experimental-wasm-legacy-eh studio/check-exception-hosts.mjs /absolute/stage [both|wattle|studio]
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { readFileSync as read, writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";
import { defaultHostEnv } from "../scripts/default-host-env.mjs";
import { digest } from "./site/worker/access.mjs";
import { commit } from "./site/worker/disk.mjs";
import { serve } from "./site/worker/service.mjs";

const [dir, route = "both"] = process.argv.slice(2);
assert.ok(isAbsolute(dir) && ["both", "wattle", "studio"].includes(route));
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const bytes = name => read(join(dir, "worker", name + ".wasm"));
const log = (label, data) => console.log(label, JSON.stringify(data));
const profile = "exceptions";
const cliDenied = /WebAssembly exception handling is not supported by the Wasmtime runtime/;
const wasmiDenied = /^Error: (exceptions proposal not enabled|exception refs not supported without the exception handling feature|exceptions support is not enabled) \(at offset 0x[0-9a-f]+\)$/;
const envForChild = { ...defaultHostEnv, PATH: "/nonexistent" };
for (const key of ["WATT_BUILD_CACHE_DIR", "WATT_TEST_CACHE_DIR", "WATT_TEST_JIT_CACHE_DIR", "WATT_TEST_JIT_CACHE_TOKEN"]) {
  delete envForChild[key];
}

// Keep the checked fixture and force the typed compiler through a separate,
// representation-preserving alias on the payload of the throwing function.
const source = read(new URL("../tests/exceptions.wat.txt", import.meta.url), "utf8");
const typed = source.replace("(module", "(module\n  (alias $Payload i32)")
  .replace("(param $n i32)", "(param $n $Payload)");
assert.ok(typed.includes("(param $n $Payload)"));
const files = {
  "reference.wat": source,
  "typed.watt": typed,
  "scalar.watt": '(module (alias $Answer i32) (func (export "caught") (result $Answer) i32.const 42) (func (export "trap") (result i32) unreachable))\n',
};
log("inputs", Object.fromEntries([
  ...Object.entries(files).map(([name, text]) => [name, sha(text)]),
  ...["compiler", "runtime", "tools", "watt"].map(name => [name, sha(bytes(name))]),
]));
function command(exe, args, expected, options) {
  const run = spawnSync(exe, args, { timeout: 60000, ...options });
  if (run.error) throw run.error;
  assert.equal(run.status, expected, [exe, ...args].join(" ") + "\n" + run.stdout + "\n" + run.stderr);
  return run;
}

// Independently validate the bytes returned by the real compiler. Only this
// local test oracle runs the fixture. The two hosts must refuse the same bytes.
function checkArtifact(label, binary) {
  command("wasm-validate", ["--enable-exceptions", "-"], 0, { input: binary });
  const api = new WebAssembly.Instance(new WebAssembly.Module(binary)).exports;
  assert.equal(api.caught(), 42);
  assert.equal(api.forward(), 44);
  assert.throws(api.uncaught, e => e instanceof WebAssembly.Exception &&
    e.is(api.value) && !e.is(api.other) && e.getArg(api.value, 0) === 43);
  assert.throws(api.trap, { name: "RuntimeError", message: /unreachable/ });
  log(label, { sha: sha(binary), bytes: binary.length, caught: 42, forward: 44, uncaught: 43, trap: "unreachable" });
}

function unsupported({ stdout, stderr }, prior = "") {
  assert.equal(stdout.toString(), prior);
  const error = stderr.toString();
  assert.match(error, cliDenied);
  assert.doesNotMatch(error, /command trapped|wasm trap|backtrace|uncaught WebAssembly exception|invalid WebAssembly/i);
}
function wattle(cwd) {
  const cli = process.env.WATT;
  assert.ok(cli && isAbsolute(cli), "Set WATT to the absolute matching CLI path");
  log("CLI", sha(read(cli)));
  const disk = "dev";
  const run = (args, code = 0, input) => command(cli, args, code, { cwd, env: envForChild, input });
  const shell = (line, code = 0) => {
    const result = run(["run", "--shell", "--disk", disk, "watt.wasm", "--"], code, line + "\n");
    const out = { line, code, stdout: result.stdout.toString(), stderr: result.stderr.toString() };
    log("WATTLE", out);
    return out;
  };
  const init = { ...files };
  for (const name of ["compiler", "tools", "watt"]) init[name + ".wasm"] = bytes(name);
  for (const [name, data] of Object.entries(init)) writeFileSync(join(cwd, name), data);
  run(["disk", "create", disk, ...Object.keys(init)]);
  shell("build reference.wat reference.wasm\nbuild typed.watt saved.wasm");
  const artifact = name => run(["disk", "cat", disk, name]).stdout;
  const saved = artifact("saved.wasm");
  assert.deepEqual(saved, artifact("reference.wasm"));
  checkArtifact("WATTLE build", saved);
  const before = read(join(cwd, disk));
  const unchanged = () => assert.equal(read(join(cwd, disk)).equals(before), true, "disk changed");

  // C0 can assemble standard WAT. The native typed path validates guest
  // output against its execution profile, including during a typed build.
  writeFileSync(join(cwd, "saved.wasm"), saved);
  run(["build", "scalar.watt", "-o", "kept.wasm", "--no-cache"]);
  const kept = read(join(cwd, "kept.wasm"));
  assert.notDeepEqual(kept, saved);
  const ordinary = args => {
    const result = run(args, 2);
    log("ordinary", { args, stderr: result.stderr.toString() });
    unsupported(result);
    assert.deepEqual(read(join(cwd, "saved.wasm")), saved);
    assert.deepEqual(read(join(cwd, "kept.wasm")), kept);
  };
  ordinary(["build", "typed.watt", "-o", "kept.wasm", "--no-cache"]);
  for (const path of ["reference.wat", "typed.watt", "saved.wasm"]) {
    ordinary(["run", path, "--invoke", "caught"]);
  }
  assert.equal(run(["run", "kept.wasm", "--invoke", "caught"]).stdout.toString(), "42\n");

  unsupported(shell("run typed.watt --invoke caught", 2));
  unchanged();
  // Observe a pending write and require rollback on a saved-module refusal.
  unsupported(shell("cp scalar.watt copy.watt\ncat copy.watt\nrun saved.wasm --invoke caught\nrun scalar.watt caught", 2), files["scalar.watt"]);
  unchanged();
  assert.match(shell("run saved.wasm --wasm-profile exceptions", 2).stderr, /usage: type help/);
  unchanged();
  const trapped = shell("run scalar.watt --invoke trap", 2);
  assert.equal(trapped.stdout, "");
  assert.match(trapped.stderr, /unreachable/);
  assert.doesNotMatch(trapped.stderr, cliDenied);
  unchanged();
  assert.equal(shell("run scalar.watt --invoke caught").stdout, "42\n");
  unchanged();
  log("WATTLE disk unchanged", sha(before));
}
if (route !== "studio") {
  const cwd = mkdtempSync(join(tmpdir(), "watt-066-"));
  const clean = () => rmSync(cwd, { force: true, recursive: true });
  const signals = ["SIGHUP", "SIGINT", "SIGTERM"];
  const stop = signal => { clean(); process.kill(process.pid, signal); };
  for (const signal of signals) process.once(signal, stop);
  try { wattle(cwd); } finally {
    for (const signal of signals) process.removeListener(signal, stop);
    clean();
  }
}

// Reuse the in-process Studio service setup from studio/test.mjs.
async function studio() {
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
  const owner = "exceptions-default";
  const disk = () => JSON.stringify([
    db.prepare("SELECT * FROM disks WHERE owner=?").all(owner),
    db.prepare("SELECT * FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
  ]);
  await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
  let before = disk();
  const unchanged = () => assert.equal(sha(disk()), sha(before), "Studio disk changed");
  const mcp = async (name, args) => {
    const result = await tool(name, args, owner);
    assert.ok(result, name);
    unchanged();
    if (name === "run") log("MCP", { args, result });
    return result;
  };
  const compiled = async path => {
    const result = await mcp("build", { path });
    assert.equal(result.isError, false, JSON.stringify(result));
    const module = result.structuredContent;
    assert.equal(module.path, path);
    assert.equal(module.revision, 1);
    const binary = Buffer.from(module.wasm, "base64");
    assert.equal(binary.length, module.bytes);
    log("MCP build", { path, sha: sha(binary), bytes: binary.length });
    return binary;
  };
  const saved = await compiled("typed.watt");
  assert.deepEqual(saved, await compiled("reference.wat"));
  checkArtifact("Studio build", saved);

  // The MCP build is read-only. Save through the actual shell, then
  // download the committed artifact independently at the new revision.
  const path = "saved.wasm";
  const built = await post({ action: "shell", raw: "build typed.watt saved.wasm", revision: 1 }, owner);
  assert.equal(built.passed, true, JSON.stringify(built));
  assert.equal(built.revision, 2);
  assert.equal(built.download.path, path);
  assert.deepEqual(Buffer.from(built.download.wasm, "base64"), saved);
  before = disk();
  const download = await post({ action: "download", path, revision: 2 }, owner);
  assert.deepEqual(Buffer.from(download.bytes, "base64"), saved);
  unchanged();

  const cmd = async (raw, fields = {}) => {
    const result = await post({ action: "shell", raw, revision: 2, ...fields }, owner);
    log("Studio", { raw, fields, result });
    unchanged();
    return result;
  };
  const scalar = call => mcp("run", { path: "scalar.watt", call });
  const control = await scalar("caught");
  assert.equal(control.isError, false);
  assert.equal(control.structuredContent.output, "42");
  const failed = await mcp("run", { path: "typed.watt", call: "caught" });
  assert.equal(failed.isError, true);
  const refusal = failed.structuredContent;
  assert.equal(refusal.passed, false);
  assert.equal(refusal.revision, 2);
  assert.equal(refusal.path, "typed.watt");
  assert.match(refusal.output, wasmiDenied);
  for (const raw of ["run typed.watt --invoke caught", "run saved.wasm --invoke caught"]) {
    const result = await cmd(raw);
    assert.equal(result.passed, false);
    assert.equal(result.revision, 2);
    assert.equal(result.output, refusal.output);
  }
  // An extra browser field cannot grant the profile. The public MCP
  // schema rejects the same field and never takes a saved binary as source.
  const injected = await cmd("run saved.wasm --invoke caught", { wasmProfile: profile });
  assert.equal(injected.passed, false);
  assert.equal(injected.output, refusal.output);
  const badPath = await mcp("run", { path, call: "caught" });
  assert.equal(badPath.isError, true);
  assert.equal(badPath.structuredContent, undefined);
  assert.match(badPath.content[0].text, /relative \.watt or \.wat path/);
  const schema = (await rpc("tools/list", {}, owner)).result.tools;
  for (const name of ["run", "build", "test"]) {
    const { inputSchema } = schema.find(tool => tool.name === name);
    assert.equal(inputSchema.additionalProperties, false);
    assert.equal(Object.hasOwn(inputSchema.properties, "wasmProfile"), false);
    const rejected = await rpc("tools/call", {
      name, arguments: { path: "typed.watt", wasmProfile: profile },
    }, owner);
    assert.equal(rejected.error?.code, -32602, JSON.stringify(rejected));
    unchanged();
  }
  assert.match((await cmd("run saved.wasm --wasm-profile exceptions")).error, /usage: type help/);
  const trapped = await scalar("trap");
  assert.equal(trapped.isError, true);
  assert.match(trapped.structuredContent.output, /unreachable/);
  assert.doesNotMatch(trapped.structuredContent.output, wasmiDenied);
  assert.deepEqual(await scalar("caught"), control);
  assert.equal((await cmd("run scalar.watt --invoke caught")).output, "42");
  log("Studio disk unchanged", sha(before));
  db.close();
}
if (route !== "wattle") await studio();
console.log("PASS WATT-066 deterministic refusal: " + route);
