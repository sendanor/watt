// Use the service's real request, SQLite and child process paths. The test
// observes process creation without replacing the executable or its output.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { initialize, loadStage, openState } from "./server.mjs";
import { nativeService } from "./native-service.mjs";
import { localHandler } from "./handler.mjs";
import { readPrivateFile } from "./ui/paths.mjs";
import { digest } from "../site/worker/access.mjs";
import { commit } from "../site/worker/disk.mjs";
import { compile } from "../site/worker/wasm.mjs";

const { WATT_NATIVE_TEST_STAGE: stage, WATT_NATIVE_TEST_STAGE_SHA256: stagePin,
  WATT_NATIVE_TEST_EXECUTABLE: cli, WATT_NATIVE_TEST_SHA256: sha256 } = process.env;

test("a selected local run cannot retry after admission, interruption or pin failure", {
  skip: !stage && !stagePin && "Set the four native test pins", timeout: 15000,
}, async t => {
  const stageFile = readPrivateFile(join(stage, "local-stage.json"));
  assert.equal(createHash("sha256").update(stageFile).digest("hex"), stagePin);
  const sealed = loadStage(stage);
  const root = mkdtempSync(join(tmpdir(), "watt-stop-"));
  const dir = join(root, "state"), scratch = join(root, "run"), executable = join(root, "watt");
  const services = [];
  let state;
  t.after(async () => {
    try {
      for (const service of services) assert.equal(await service.shutdown(), true);
    } finally {
      state?.database.close();
      rmSync(root, { force: true, recursive: true });
    }
  });
  const token = initialize(dir);
  state = openState(dir);
  mkdirSync(scratch, { mode: 0o700 });
  copyFileSync(cli, executable);
  chmodSync(executable, 0o700);
  const origin = "http://127.0.0.1:8787";
  const cookie = state.auth.login(token, origin).cookie.split(";")[0];
  const owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
  const profile = await digest("profile:" + owner);
  const code = '(module (func (export "main") (result i32) i32.const 42))';
  const files = { "answer.watt": code };
  const bytes = compile(sealed.modules.compiler, files, "answer.watt");
  const artifacts = { "answer.wasm": Buffer.from(bytes).toString("base64") };
  await commit(state.env.DB, owner, { revision: 0, directories: [], files, artifacts });
  const head = () => state.database.prepare("SELECT * FROM disks").all();
  const prior = head();
  const parts = () => state.database.prepare("SELECT * FROM disk_parts ORDER BY rowid").all();
  const content = parts();
  const config = { enabled: true, executable, sha256, scratch, inputBytes: 65536,
    outputBytes: 4096, timeoutMs: 2000, fuel: 1_000_000, active: 1, retained: 2 };
  const context = { ...state, ...sealed, origin };
  const make = options => {
    const service = nativeService({ ...context, nativeConfig: { ...config, ...options } });
    services.push(service);
    return service;
  };
  assert.throws(() => make({ sha256: "0".repeat(64) }), /stage/);
  assert.throws(() => make({ scratch: dir }), /separate/);
  assert.throws(() => make({ active: undefined }), /limits/);
  const selected = make({});
  const call = async (service, signal) => {
    const handle = localHandler({ ...context, service: service?.service });
    const res = await handle(new Request(origin + "/api/studio", {
      method: "POST", signal, headers: { Host: new URL(origin).host, Origin: origin,
        Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile, "Content-Type": "application/json" },
      body: JSON.stringify({ action: "shell", raw: "run answer.wasm", revision: 1 }),
    }));
    assert.equal(res.status, 200);
    return res.json();
  };
  const publicResult = { revision: 1, output: "42", passed: true };
  const executionProfile = { engine: "Wasmtime", version: "48.0.12", fuel: config.fuel, unit: "Wasmtime fuel" };
  const failure = (errorCode, output) => ({ revision: 1, passed: false, errorCode, output, executionProfile });
  const denied = failure("host_error", "Error: Native execution failed");
  const cancelled = failure("cancelled", "Error: Execution cancelled");
  const completed = { ...publicResult, executionProfile };
  const children = [];
  let started;
  const spawn = ChildProcess.prototype.spawn;
  t.mock.method(ChildProcess.prototype, "spawn", function(options) {
    const rc = spawn.call(this, options);
    if (options.file === executable) {
      const record = { exit: false, close: false };
      children.push(record);
      this.once("exit", () => { record.exit = true; });
      this.once("close", () => { record.close = true; });
      const action = started;
      started = undefined;
      if (action) this.once("spawn", action);
    }
    return rc;
  });

  assert.deepEqual(await call(), publicResult);
  assert.deepEqual(await call(make({ inputBytes: 1 })), denied);
  assert.deepEqual(await call(make({ timeoutMs: 1 })), failure("timeout", "Error: Execution deadline exceeded"));
  assert.equal(children.length, 0);
  const controller = new AbortController();
  started = () => controller.abort();
  assert.deepEqual(await call(selected, controller.signal), cancelled);
  assert.deepEqual(children, [{ exit: true, close: true }]);
  assert.deepEqual(await call(selected), completed);
  assert.equal(children.length, 2);

  const other = make({});
  started = () => { void other.shutdown(); };
  assert.deepEqual(await call(other), cancelled);
  assert.equal(await other.shutdown(), true);
  assert.deepEqual(await call(other), denied);
  assert.equal(children.length, 3);
  assert.deepEqual(await call(selected), completed);

  chmodSync(executable, 0o500);
  assert.deepEqual(await call(selected), denied);
  assert.equal(children.length, 4);
  assert.ok(children.every(child => child.exit && child.close));
  assert.deepEqual(readdirSync(scratch), []);
  assert.deepEqual(head(), prior);
  assert.deepEqual(parts(), content);
});
