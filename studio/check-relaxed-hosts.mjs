// Check deterministic host refusals with Node.js 24, WABT and an existing Studio stage.
// WATT=/absolute/watt node studio/check-relaxed-hosts.mjs /absolute/stage [both|wattle|studio]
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
import { encode } from "./site/worker/toolset.mjs";

const [dir, route = "both"] = process.argv.slice(2);
assert.ok(isAbsolute(dir) && ["both", "wattle", "studio"].includes(route));
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const bytes = name => read(join(dir, "worker", name + ".wasm"));
const log = (label, data) => console.log(label, JSON.stringify(data));
const profile = "relaxed-simd";
const wasmOption = "--wasm-profile " + profile;
const envForChild = { ...defaultHostEnv, PATH: "/nonexistent" };
delete envForChild.WATT_BUILD_CACHE_DIR;
delete envForChild.WATT_TEST_CACHE_DIR;

// Use the actual reference negative. Change only the second input and opcode for
// Q15. Neither input exercises an ambiguous lane, so all four variants return 42.
const source = read(new URL("../tests/references/disabled.txt", import.meta.url), "utf8")
  .split(/\r?\n/).filter(line => line.includes("i8x16.relaxed_swizzle"));
assert.equal(source.length, 1);
const [swizzle] = source;
const q15 = swizzle.replace("0x03020100", "0x00007fff").replace("i8x16.relaxed_swizzle", "i16x8.relaxed_q15mulr_s");
const files = {
  "scalar.wat": '(module (func (export "main") (result i32) i32.const 42))\n',
  "stable.wat": swizzle.replace("i8x16.relaxed_swizzle", "i8x16.swizzle"),
  "fixed.wat": q15.replace("i16x8.relaxed_q15mulr_s", "i16x8.q15mulr_sat_s"),
  "swizzle.wat": swizzle, "q15.wat": q15,
};
const denied = ["swizzle", "q15"];
const artifacts = {};
const near = name => {
  const match = /\w+\.relaxed_/.exec(files[name + ".wat"]);
  assert.ok(match);
  return new RegExp("near byte " + Buffer.byteLength(match.input.slice(0, match.index)) + "\\b");
};
function command(exe, args, expected, options) {
  const run = spawnSync(exe, args, { timeout: 60000, ...options });
  if (run.error) throw run.error;
  assert.equal(run.status, expected, [exe, ...args].join(" ") + "\n" + run.stdout + "\n" + run.stderr);
  return run;
}
for (const [path, input] of Object.entries(files)) {
  const binary = path.replace(/\.wat$/, ".wasm");
  const relaxed = input.includes(".relaxed_");
  const args = ["-", "-o", "-"];
  if (relaxed) {
    const off = command("wat2wasm", args, 1, { input });
    assert.match(off.stderr.toString(), /relaxed_/);
    args.unshift("--enable-relaxed-simd");
  }
  const wat = command("wat2wasm", args, 0, { input }).stdout;
  // A malformed binary or missing export must never count as a refusal.
  assert.equal(new WebAssembly.Instance(new WebAssembly.Module(wat)).exports.main(), 42);
  artifacts[binary] = wat;
  log("oracle", { path, sha: sha(wat), main: 42, relaxed });
}
log("inputs", Object.fromEntries(["compiler", "runtime", "tools", "watt"].map(name => [name, sha(bytes(name))])));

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
  const init = { ...files, ...artifacts };
  for (const name of ["compiler", "tools", "watt"]) init[name + ".wasm"] = bytes(name);
  for (const [name, data] of Object.entries(init)) writeFileSync(join(cwd, name), data);
  run(["disk", "create", disk, ...Object.keys(init)]);
  shell("build stable.wat kept.wasm");
  const before = read(join(cwd, disk));
  const unchanged = () => assert.equal(read(join(cwd, disk)).equals(before), true, "disk changed");
  assert.equal(shell("run kept.wasm").stdout, "42\n");
  for (const name of denied) {
    for (const op of ["build " + name + ".wat kept.wasm", "run " + name + ".wat"]) {
      const result = shell(op, 2);
      assert.equal(result.stdout, "");
      assert.match(result.stderr, near(name));
      unchanged();
    }
    // Read the pending write back before the real saved-module failure. The
    // shell's subsequent command must not run or publish the temporary copy.
    const rejected = shell("cp scalar.wat copy.wat\ncat copy.wat\nrun " + name + ".wasm\nrun kept.wasm", 2);
    assert.equal(rejected.stdout, files["scalar.wat"]);
    assert.match(rejected.stderr, /relaxed SIMD/i);
    unchanged();
  }
  for (const path of ["stable.wasm", "swizzle.wasm"]) {
    const rejected = shell("run " + path + " " + wasmOption, 2);
    assert.equal(rejected.stdout, "");
    assert.match(rejected.stderr, /usage: type help/);
    unchanged();
  }
  assert.equal(shell("run fixed.wat\nrun scalar.wasm\nrun kept.wasm").stdout, "42\n42\n42\n");
  unchanged();
  log("WATTLE disk unchanged", sha(before));
}
if (route !== "studio") {
  const cwd = mkdtempSync(join(tmpdir(), "watt-068-"));
  try { wattle(cwd); } finally { rmSync(cwd, { force: true, recursive: true }); }
}

// Reuse the in-process Studio service setup from studio/test.mjs (4213306).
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
  const owner = "relaxed-default";
  const disk = () => JSON.stringify([
    db.prepare("SELECT * FROM disks WHERE owner=?").all(owner),
    db.prepare("SELECT * FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
  ]);
  await commit(env.DB, owner, {
    revision: 0, directories: [], files,
    artifacts: Object.fromEntries(Object.entries(artifacts).map(([name, data]) => [name, encode(data)])),
  });
  const before = disk();
  const unchanged = () => assert.equal(sha(disk()), sha(before), "Studio disk changed");
  const cmd = async (raw, fields = {}) => {
    const result = await post({ action: "shell", raw, revision: 1, ...fields }, owner);
    log("Studio", { raw, fields, result });
    unchanged();
    return result;
  };
  const mcp = async path => {
    const result = await tool("run", { path }, owner);
    log("MCP", { path, result });
    unchanged();
    return result;
  };
  const schema = (await rpc("tools/list", {}, owner)).result.tools;
  for (const name of ["run", "build", "test"]) {
    const { inputSchema } = schema.find(tool => tool.name === name);
    assert.equal(inputSchema.additionalProperties, false);
    assert.equal(Object.hasOwn(inputSchema.properties, "wasmProfile"), false);
    const rejected = await rpc("tools/call", {
      name, arguments: { path: "stable.wat", wasmProfile: profile },
    }, owner);
    assert.equal(rejected.error?.code, -32602, JSON.stringify(rejected));
    unchanged();
  }
  assert.equal((await cmd("run stable.wasm")).output, "42");
  for (const name of denied) {
    const raw = "run " + name + ".wasm";
    const failed = await cmd(raw);
    assert.equal(failed.passed, false);
    assert.match(failed.output, /^Error:.*relaxed SIMD/i);
    // Browser JSON can carry an extra field. It supplies no runtime grant.
    assert.deepEqual(await cmd(raw, { wasmProfile: profile }), failed);
    for (const line of ["run " + name + ".wat", "build " + name + ".wat stable.wasm"]) {
      const sourceError = await cmd(line);
      assert.match(sourceError.error, near(name));
      assert.equal(sourceError.output, undefined);
    }
    const error = await mcp(name + ".wat");
    assert.equal(error.isError, true);
    assert.equal(error.structuredContent, undefined);
    // MCP sanitizes guest errors beginning with "unknown operator".
    assert.equal(error.content[0].text, "Wasm execution failed.");
  }
  const badPath = await mcp("swizzle.wasm");
  assert.equal(badPath.isError, true);
  assert.match(badPath.content[0].text, /relative \.watt or \.wat path/);
  assert.match((await cmd("run stable.wasm " + wasmOption)).error, /usage: type help/);
  for (const path of ["stable.wat", "fixed.wat", "scalar.wat"]) {
    const result = await mcp(path);
    assert.equal(result.isError, false);
    assert.equal(result.structuredContent.output, "42");
    assert.equal(result.structuredContent.revision, 1);
  }
  assert.equal((await cmd("run stable.wasm")).output, "42");
  log("Studio disk unchanged", sha(before));
  db.close();
}
if (route !== "wattle") await studio();
console.log("PASS WATT-068 deterministic refusal: " + route);
