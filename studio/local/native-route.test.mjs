import assert from "node:assert/strict";
import { ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { initialize, listener, loadStage, openState } from "./server.mjs";
import { digest } from "../site/worker/access.mjs";
import { commit } from "../site/worker/disk.mjs";
import { compile } from "../site/worker/wasm.mjs";

const stage = process.env.WATT_NATIVE_TEST_STAGE;
const stageSha256 = process.env.WATT_NATIVE_TEST_STAGE_SHA256;
const executable = process.env.WATT_NATIVE_TEST_EXECUTABLE;
const sha256 = process.env.WATT_NATIVE_TEST_SHA256;
const fuel = 1_000;
const executionProfile = { engine: "Wasmtime", version: "48.0.12", fuel, unit: "Wasmtime fuel" };

test("operator-pinned native run preserves local Studio and read-only MCP contracts", {
  skip: !stage && !stageSha256 && "Set WATT_NATIVE_TEST_STAGE and WATT_NATIVE_TEST_STAGE_SHA256 for the sealed local stage",
  timeout: 20_000,
}, async t => {
  assert.ok(stage && stageSha256 && executable && sha256, "The sealed stage and executable pins are required");
  const receipt = readFileSync(join(stage, "local-stage.json"));
  assert.equal(createHash("sha256").update(receipt).digest("hex"), stageSha256);
  const manifest = JSON.parse(receipt);
  assert.equal(manifest.watt_sha256, sha256);
  const staged = loadStage(stage);
  assert.equal(staged.wattSha256, sha256);

  const root = mkdtempSync(join(tmpdir(), "watt-native-route-"));
  const statePath = join(root, "state");
  const scratch = join(root, "scratch");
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
  const owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
  const square = '(module (func (export "main") (result i32) i32.const 42))';
  const moduleArtifact = source => Buffer.from(
    compile(staged.modules.compiler, { "fixture.watt": source }, "fixture.watt"),
  ).toString("base64");
  // An actual compiler with distinct Wasm bytes, suitable for a real
  // override of source compilation. The custom section has no semantics.
  const alternate = Buffer.concat([staged.modules.compilerBytes, Buffer.from([0, 4, 3, 0x61, 0x6c, 0x74])]);
  assert.equal(WebAssembly.validate(alternate), true);
  // Cross a real function boundary to trigger the next fuel check.
  const fuelProgram = '(module (func $id (param i32) (result i32) local.get 0) ' +
      '(func (export "main") (result i32) i32.const 0 ' + 'i32.const 1 i32.add '.repeat(fuel) + 'call $id))';
  const grow = '(module (memory 0) (func (export "main") (result i32) i32.const 1 memory.grow))';
  const artifacts = {
    "grow.wasm": moduleArtifact(grow),
    "answer.wasm": moduleArtifact(square),
    "alt.wasm": alternate.toString("base64"),
    "argument.wasm": moduleArtifact('(module (func (export "main") (param i32) (result i32) local.get 0))'),
    "memory.wasm": moduleArtifact('(module (memory 1) (func (export "main") (result i32) i32.const 17))'),
    "imports.wasm": moduleArtifact('(module (import "probe" "value" (func $value (result i32))) (func (export "main") (result i32) call $value))'),
    "trap.wasm": moduleArtifact('(module (func (export "main") (result i32) unreachable))'),
    "fuel.wasm": moduleArtifact(fuelProgram),
  };
  const files = {
    "answer.watt": square,
    "grow.watt": grow,
    "trap.watt": '(module (func (export "main") (result i32) unreachable))',
    "fuel.watt": fuelProgram,
    "negative.watt": '(module (func (export "main") (result i32) i32.const -2147483648))',
  };
  assert.deepEqual(await commit(state.env.DB, owner, { revision: 0, directories: [], files, artifacts }),
    { revision: 1 });
  server = listener({ ...state, ...staged, nativeConfig: {
    enabled: true, executable, sha256, scratch, inputBytes: 64 * 1024, outputBytes: 4096,
    timeoutMs: 2000, fuel, active: 1, retained: 20,
  } });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const origin = "http://127.0.0.1:" + server.address().port;
  async function send(path, body, headers = {}, method = "POST") {
    const response = await fetch(origin + path, {
      method,
      headers: { Origin: origin, "Content-Type": "application/json", Connection: "close", ...headers },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: response.status, headers: response.headers, body: await response.json() };
  }
  const login = await send("/api/local/sign-in", { token });
  assert.equal(login.status, 200);
  const cookie = login.headers.get("set-cookie").split(";")[0];
  const session = await send("/api/local/session", undefined, { Cookie: cookie }, "GET");
  assert.equal(session.status, 200);
  const auth = { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": session.body.profile };
  const ui = (data, headers = {}) => send("/api/studio", data, { ...auth, ...headers });
  const connected = await ui({ action: "connect", label: "Native route test", writable: false });
  assert.equal(connected.status, 200);
  const rpc = (name, args, headers = {}) => send("/api/mcp", {
    jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args },
  }, { Authorization: "Bearer " + connected.body.token, ...headers });

  const identity = await digest("limits:" + owner);
  const buckets = ["minute", "day"].flatMap(period =>
    ["user:" + identity, "site"].map(scope => "compute:" + period + ":" + scope));
  const quota = state.database.prepare("SELECT until,used FROM limits WHERE bucket=?");
  let chargedRuns = 0;
  async function charge(expected, work) {
    const before = buckets.map(bucket => quota.get(bucket));
    const reply = await work();
    for (const [i, bucket] of buckets.entries()) {
      const after = quota.get(bucket);
      if (expected === 0) assert.deepEqual(after, before[i], bucket);
      else assert.equal(after?.used, after?.until === before[i]?.until ? (before[i]?.used ?? 0) + 1 : 1, bucket);
    }
    chargedRuns += expected;
    return reply;
  }
  async function shell(raw, body = {}, headers = {}, expectedCharge = 1) {
    const result = await charge(expectedCharge, () => ui({ action: "shell", raw, revision: 1, ...body }, headers));
    assert.equal(result.status, 200, raw);
    return result.body;
  }
  async function run(args, headers) {
    const reply = await charge(1, () => rpc("run", args, headers));
    assert.equal(reply.status, 200);
    assert.equal(reply.body.result.isError, false);
    const result = reply.body.result.structuredContent;
    assert.deepEqual(JSON.parse(reply.body.result.content[0].text), result);
    return result;
  }

  const before = await ui({ action: "workspace" });
  assert.equal(before.status, 200);
  const headers = { "X-Watt-Native": "0", "X-Watt-Native-Fuel": "1", "X-Watt-Native-Executable": "/untrusted" };
  const spawn = t.mock.method(ChildProcess.prototype, "spawn");
  for (const dirty of [true, false]) {
    const direct = await charge(1, () => ui({
      action: "run", path: "answer.watt", revision: 1, dirty, current: "answer.watt",
    }));
    assert.equal(direct.status, 200);
    assert.deepEqual(direct.body, { revision: 1, path: "answer.watt", output: "42", passed: true });
    assert.equal(spawn.mock.callCount(), 0);
  }
  // The trusted host setting applies to interpreted programs, even
  // when this listener also admits native memoryless programs.
  state.env.WATT_STUDIO_PROGRAM_MEMORY_BYTES = "65535";
  const answer = { revision: 1, output: "42", passed: true, executionProfile };
  assert.deepEqual(await shell("run answer.wasm", { nativeConfig: { enabled: false, fuel: 1 } }, headers), answer);
  assert.deepEqual(await run({ path: "answer.watt" }, headers), { ...answer, path: "answer.watt" });
  assert.equal(spawn.mock.callCount(), 2);
  for (const [limit, output] of [["65535", "-1"], ["65536", "0"]]) {
    state.env.WATT_STUDIO_PROGRAM_MEMORY_BYTES = limit;
    const interpreted = { revision: 1, passed: true, output };
    assert.deepEqual(await shell("run grow.wasm"), interpreted);
    assert.deepEqual(await run({ path: "grow.watt" }), { ...interpreted, path: "grow.watt" });
    assert.equal(spawn.mock.callCount(), 2);
  }
  delete state.env.WATT_STUDIO_PROGRAM_MEMORY_BYTES;
  spawn.mock.restore();
  assert.deepEqual(await run({ path: "negative.watt" }), { ...answer, path: "negative.watt", output: "-2147483648" });
  assert.deepEqual(await shell("--compiler alt.wasm run answer.wasm"), answer);

  const forged = await charge(0, () => rpc("run", { path: "answer.watt", nativeConfig: { enabled: true } }));
  assert.equal(forged.body.error.code, -32602);
  const malformed = await charge(0, () => rpc("run", { path: "answer.watt", call: null }));
  assert.equal(malformed.body.error.code, -32602);
  const denied = await charge(0, () => rpc("write_source", { path: "denied.watt", revision: 1, source: "(module)" }));
  assert.equal(denied.body.error.code, -32003);

  const fallback = output => ({ revision: 1, output, passed: true });
  assert.deepEqual(await shell("--compiler alt.wasm run answer.watt"), fallback("42"));
  assert.deepEqual(await shell("run argument.wasm --invoke main -7"), fallback("-7"));
  assert.deepEqual(await shell("run memory.wasm", { native: true }, { "X-Watt-Native": "1" }), fallback("17"));
  const imported = await shell("run imports.wasm");
  assert.equal(imported.passed, false);
  assert.match(imported.output, /^Error:/);
  assert.equal(Object.hasOwn(imported, "executionProfile"), false);
  assert.deepEqual(await shell("run answer.wasm", { dirty: true, current: "answer.watt" }, {}, 0), { save: true });

  for (const [file, output, errorCode] of [
    ["fuel.wasm", "Error: Fuel exhausted", "fuel_exhausted"],
    ["trap.wasm", "Error: WebAssembly trap", "wasm_trap"],
  ]) {
    const result = await shell("run " + file);
    assert.equal(result.passed, false);
    assert.equal(result.revision, 1);
    assert.equal(result.output, output);
    assert.equal(result.errorCode, errorCode);
    const { executionProfile: profile, ...publicResult } = result;
    assert.deepEqual(profile, executionProfile);
    assert.deepEqual(publicResult, { revision: 1, output, passed: false, errorCode });
    const path = file.slice(0, -4) + "watt";
    const reply = await charge(1, () => rpc("run", { path }));
    assert.equal(reply.body.result.isError, true);
    assert.deepEqual(reply.body.result.structuredContent, { ...result, path });
  }

  assert.equal(chargedRuns, 18);
  const after = await ui({ action: "workspace" });
  assert.equal(after.status, 200);
  assert.deepEqual(after.body, before.body);
  assert.deepEqual(readdirSync(scratch), []);
});
