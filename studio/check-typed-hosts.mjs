// Node.js 24 and a matching stage. No local runner or compiler override.
// WATT=/absolute/watt node studio/check-typed-hosts.mjs /absolute/stage [both|wattle|studio]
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
const wasmi = "Error: WATT Studio's Wasmi 0.46.0 interpreter does not support typed function references";
const memory64 = /WebAssembly memory64 is not supported by the Wasmtime runtime/;
const fixture = name => read(new URL("../tests/typed-references/" + name, import.meta.url), "utf8");
const calls = fixture("calls.wat.txt");
const alias = calls.replace("(module", "(module\n  (alias $Answer i32)")
  .replace('(export "main") (result i32)', '(export "main") (result $Answer)');
assert.ok(alias.includes("(result $Answer)"));

// Match typed_calls_are_a_host_limitation_only_for_valid_input in runtime/src/tests.rs.
// The load is valid only with an i64 address. The call follows the load.
const wide = `(module (type $t (func (result i32))) (memory i64 1)
        (func $f (export "f") (type $t) i32.const 42)
        (func (export "main") (result i32)
            i64.const 0 i32.load drop ref.func $f call_ref $t))`;
const files = {
  "calls.wat": calls,
  "calls.watt": alias,
  "wide.wat": wide,
  "bad-wide.wat": wide.replace("i64.const 0", "i32.const 0"),
  "bad-call.wat": fixture("invalid.txt").split("\n").find(line => line.includes("ref.func $wrong call_ref")),
  "scalar.watt": '(module (alias $Answer i32) (func (export "main") (result $Answer) i32.const 42))\n',
};
const invalid = ["bad-call.wat", "bad-wide.wat"];
const raw = {}, saved = {};
log("inputs", Object.fromEntries([
  ...Object.entries(files).map(([name, text]) => [name, sha(text)]),
  ...["compiler", "runtime", "tools", "watt"].map(name => [name, sha(bytes(name))]),
]));

// The independent Node oracle only sees trusted test fixtures. Check the
// actual reference calls and the two null traps before testing refusals.
function inspect(label, binary, isWide) {
  const api = new WebAssembly.Instance(new WebAssembly.Module(binary)).exports;
  assert.equal(api.main(), 42);
  if (!isWide) {
    assert.equal(api.tail(), 42);
    for (const name of ["null_call", "null_tail"]) assert.throws(api[name], WebAssembly.RuntimeError);
    // Both helper bodies end with local.get 0, the call with its small
    // type index, then end. Do not assume the same type numbering in C0.
    for (const opcode of [0x14, 0x15]) {
      const index = binary.indexOf(Buffer.from([0x20, 0, opcode]));
      assert.ok(index > 0 && binary[index + 3] < 128 && binary[index + 4] === 0x0b, label);
    }
  }
  log(label, { sha: sha(binary), bytes: binary.length, main: 42, tail: isWide ? undefined : 42 });
}

function compilerRejection(path, error) {
  assert.match(error, /invalid or unsupported source near byte \d+/);
  if (path === "bad-wide.wat") {
    assert.match(error, /TYPE_MISMATCH/);
    assert.equal(error.match(/near byte (\d+)/)[1], String(files[path].indexOf("i32.load")));
  }
  assert.doesNotMatch(error, /does not support typed function references|memory64 is not supported/);
}

function wattle(cwd) {
  const cli = process.env.WATT;
  assert.ok(cli && isAbsolute(cli), "Set WATT to the absolute matching CLI path");
  log("CLI", sha(read(cli)));
  const env = { ...defaultHostEnv, PATH: "/nonexistent" };
  for (const key of ["WATT_BUILD_CACHE_DIR", "WATT_TEST_CACHE_DIR", "WATT_TEST_JIT_CACHE_DIR", "WATT_TEST_JIT_CACHE_TOKEN"]) {
    delete env[key];
  }
  function run(args, expected = 0, input) {
    const result = spawnSync(cli, args, { cwd, env, input, timeout: 60000 });
    if (result.error) throw result.error;
    assert.equal(result.status, expected, args.join(" ") + "\n" + result.stdout + "\n" + result.stderr);
    return result;
  }
  const get = name => read(join(cwd, name));
  const disk = "dev";
  const shell = (line, status = 0) => {
    const result = run(["run", "--shell", "--disk", disk, "watt.wasm", "--"], status, line + "\n");
    log("WATTLE", { line, status, stdout: result.stdout.toString(), stderr: result.stderr.toString() });
    return result;
  };
  const init = { ...files };
  for (const name of ["compiler", "tools", "watt"]) init[name + ".wasm"] = bytes(name);
  for (const [name, data] of Object.entries(init)) writeFileSync(join(cwd, name), data);
  const build = (path, out, code = 0) => run(["build", path, "--no-cache", "-o", out], code);
  for (const name of ["calls", "wide"]) {
    const out = name + "-c0.wasm";
    build(name + ".wat", out);
    raw[out] = get(out);
    inspect("C0 " + name, raw[out], name === "wide");
  }
  build("calls.watt", "typed.wasm");
  const kept = get("typed.wasm");
  for (const path of invalid) {
    const failed = build(path, "typed.wasm", 2);
    assert.match(failed.stderr.toString(), /type mismatch/i);
    assert.deepEqual(get("typed.wasm"), kept);
  }
  for (const [path, name] of [["calls.wat", "main"], ["calls.watt", "tail"], ["calls-c0.wasm", "tail"]]) {
    assert.equal(run(["run", path, "--invoke", name]).stdout.toString(), "42\n");
  }
  function denied(result) {
    assert.equal(result.stdout.length, 0);
    assert.match(result.stderr.toString(), memory64);
  }
  denied(run(["run", "wide-c0.wasm"], 2));

  run(["disk", "create", disk, ...Object.keys(init), ...Object.keys(raw)]);
  shell("build calls.wat calls.wasm\nbuild calls.watt typed.wasm\nbuild wide.wat wide.wasm");
  const artifact = name => run(["disk", "cat", disk, name]).stdout;
  saved.calls = artifact("calls.wasm");
  saved.wide = artifact("wide.wasm");
  assert.deepEqual(saved.calls, artifact("typed.wasm"));
  assert.deepEqual(saved.calls, kept);
  inspect("WATTLE calls", saved.calls, false);
  inspect("WATTLE wide", saved.wide, true);
  const before = get(disk);
  const unchanged = () => assert.equal(get(disk).equals(before), true, "WATTLE disk changed");
  for (const path of invalid) {
    const failed = shell("build " + path + " calls.wasm", 2);
    assert.equal(failed.stdout.length, 0);
    compilerRejection(path, failed.stderr.toString());
    unchanged();
  }
  for (const path of ["wide.wat", "wide.wasm"]) {
    denied(shell("run " + path, 2));
    unchanged();
  }
  const commands = ["calls.wat main", "calls.watt tail", "calls-c0.wasm main", "calls.wasm tail", "scalar.watt main"];
  assert.equal(shell(commands.map(args => "run " + args).join("\n")).stdout.toString(), "42\n".repeat(commands.length));
  unchanged();
  log("WATTLE disk unchanged", sha(before));
}
if (route !== "studio") {
  const cwd = mkdtempSync(join(tmpdir(), "watt-061-"));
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
  const names = ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"];
  const modules = Object.fromEntries(names.map(name => [name, new WebAssembly.Module(bytes(name))]));
  const worker = name => import(pathToFileURL(join(dir, "worker", name + ".mjs")).href);
  modules.reviewFindings = (await worker("evidence")).reviewFindings;
  for (const name of ["compiler", "source", "editor"]) modules[name + "Bytes"] = bytes(name);
  modules.catalog = (await worker("catalog")).default;
  const db = new DatabaseSync(":memory:");
  for (const migration of [
    "0000_married_energizer", "0001_loose_caretaker", "0002_busy_morbius",
    "0003_disk_parts", "0004_assistant_threads",
  ]) db.exec(read(new URL("./site/drizzle/" + migration + ".sql", import.meta.url), "utf8"));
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
  async function post(data, user, endpoint = "/api/studio", status = 200) {
    const origin = "https://studio.test";
    const req = new Request(origin + endpoint, {
      method: "POST",
      headers: {
        "X-Watt-Studio": "1",
        "X-Watt-Profile": await digest("profile:" + user),
        origin,
        "Content-Type": "application/json",
        "oai-authenticated-user-id": user,
      },
      body: JSON.stringify(data),
    });
    const response = await serve(req, env, modules);
    assert.equal(response.status, status, JSON.stringify(data));
    assert.equal(response.headers.get("cache-control"), "private, no-store");
    return response.json();
  }
  const rpc = (method, params, user) =>
    post({ jsonrpc: "2.0", id: 1, method, params }, user, "/mcp");
  const tool = async (name, args = {}, user) =>
    (await rpc("tools/call", { name, arguments: args }, user)).result;
  const schema = (await rpc("tools/list", {}, "typed-calls")).result.tools;
  for (const name of ["run", "build"]) {
    const { inputSchema } = schema.find(tool => tool.name === name);
    assert.deepEqual(inputSchema.required, ["path"]);
    assert.equal(inputSchema.additionalProperties, false);
    for (const field of ["raw", "wasm", "wasmProfile"]) assert.ok(!Object.hasOwn(inputSchema.properties, field));
  }

  // Each project starts at revision one with the bundled tools. MCP build
  // is read-only. Only a successful shell build may commit revision two.
  async function project(name, path, bad) {
    const owner = "typed-" + name;
    const target = name + ".wasm";
    const original = name + "-c0.wasm";
    const artifacts = raw[original] ? { [original]: raw[original].toString("base64") } : {};
    await commit(env.DB, owner, { revision: 0, directories: [], files: { ...files }, artifacts });
    const disk = () => JSON.stringify([
      db.prepare("SELECT * FROM disks WHERE owner=?").all(owner),
      db.prepare("SELECT * FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
    ]);
    let before = disk();
    const unchanged = () => assert.equal(sha(disk()), sha(before), owner + " disk changed");
    const mcp = async (op, args) => {
      const result = await tool(op, args, owner);
      assert.ok(result, op);
      unchanged();
      return result;
    };
    const compiled = async path => {
      const result = await mcp("build", { path });
      assert.equal(result.isError, false, JSON.stringify(result));
      const data = result.structuredContent;
      assert.equal(data.revision, 1);
      assert.equal(data.path, path);
      const binary = Buffer.from(data.wasm, "base64");
      assert.equal(binary.length, data.bytes);
      return binary;
    };
    const binary = await compiled(path);
    if (name === "calls") assert.deepEqual(await compiled("calls.wat"), binary);
    if (saved[name]) assert.deepEqual(binary, saved[name]);
    inspect("Studio " + name, binary, name === "wide");
    const built = await post({ action: "shell", raw: "build " + path + " " + target, revision: 1 }, owner);
    assert.equal(built.passed, true, JSON.stringify(built));
    assert.equal(built.revision, 2);
    assert.equal(built.download.path, target);
    assert.deepEqual(Buffer.from(built.download.wasm, "base64"), binary);
    before = disk();
    const download = async (path, expected) => {
      const result = await post({ action: "download", path, revision: 2 }, owner);
      assert.deepEqual(Buffer.from(result.bytes, "base64"), expected);
      unchanged();
    };
    const shell = async (raw, status = 200) => {
      const result = await post({ action: "shell", raw, revision: 2 }, owner, "/api/studio", status);
      log("Studio", { raw, result });
      unchanged();
      return result;
    };
    const run = async (path, call, output) => {
      const result = await mcp("run", { path, call });
      log("MCP", { path, call, result });
      assert.equal(result.isError, output === wasmi);
      assert.deepEqual(result.structuredContent, { revision: 2, path, passed: output !== wasmi, output });
    };
    await run(path, "main", wasmi);
    if (name === "calls") await run("calls.wat", "tail", wasmi);
    const refused = await mcp("run", { path: target, call: "main" });
    assert.equal(refused.isError, true);
    assert.equal(refused.structuredContent, undefined);
    assert.match(refused.content[0].text, /relative \.watt or \.wat path/);
    const inputs = [path, target];
    if (raw[original]) {
      await download(original, raw[original]);
      inputs.push(original);
    }
    for (const input of inputs) {
      const call = name === "calls" && input === target ? "tail" : "main";
      const result = await shell("run " + input + " --invoke " + call);
      assert.deepEqual(result, { revision: 2, passed: false, output: wasmi });
    }

    const failed = await shell("build " + bad + " " + target, 400);
    assert.equal(failed.output, undefined);
    compilerRejection(bad, failed.error);
    const invalid = await mcp("build", { path: bad });
    assert.equal(invalid.isError, true);
    assert.equal(invalid.structuredContent, undefined);
    // The Sites MCP endpoint sanitizes source diagnostics.
    assert.equal(invalid.content[0].text, "Wasm execution failed.");
    await download(target, binary);
    await run("scalar.watt", "main", "42");
    assert.deepEqual(await shell("run scalar.watt"), { revision: 2, passed: true, output: "42" });
    log("Studio disk unchanged", { owner, revision: 2, sha: sha(before) });
    return binary;
  }
  await project("calls", "calls.watt", "bad-call.wat");
  const actual = await project("wide", "wide.wat", "bad-wide.wat");

  // A bad source never reaches Wasmi. Change only the address opcode in
  // the fresh binary and exercise the saved-module route independently.
  const wrong = Buffer.from(actual);
  const load = Buffer.from([0x42, 0x00, 0x28]); // i64.const 0, i32.load
  const at = wrong.indexOf(load);
  assert.ok(at > 0 && at === wrong.lastIndexOf(load));
  wrong[at] = 0x41; // i32.const
  assert.equal(WebAssembly.validate(wrong), false);
  const owner = "typed-wrong-width";
  const artifact = wrong.toString("base64");
  await commit(env.DB, owner, { revision: 0, directories: [], files: {}, artifacts: { "wrong.wasm": artifact } });
  const result = await post({ action: "shell", raw: "run wrong.wasm", revision: 1 }, owner);
  log("Studio wrong width", { sha: sha(wrong), result });
  assert.equal(result.passed, false);
  assert.equal(result.revision, 1);
  assert.match(result.output, /^Error: .+/);
  assert.notEqual(result.output, wasmi);
  assert.equal((await post({ action: "download", path: "wrong.wasm", revision: 1 }, owner)).bytes, artifact);
  db.close();
}
if (route !== "wattle") await studio();
console.log("PASS WATT-061/058 default typed dispatch and memory width checks: " + route);
