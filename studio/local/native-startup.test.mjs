import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { initialize, loadStage, openState } from "./server.mjs";
import { commit, snapshot } from "../site/worker/disk.mjs";
import { compile } from "../site/worker/wasm.mjs";

const stage = process.env.WATT_NATIVE_TEST_STAGE;
const stageSha256 = process.env.WATT_NATIVE_TEST_STAGE_SHA256;
const executable = process.env.WATT_NATIVE_TEST_EXECUTABLE;
const sha256 = process.env.WATT_NATIVE_TEST_SHA256;
const serverFile = fileURLToPath(new URL("./server.mjs", import.meta.url));

const memoryKey = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
const options = {
  skip: (!stage && !stageSha256) ? "Set WATT_NATIVE_TEST_STAGE and WATT_NATIVE_TEST_STAGE_SHA256 for the sealed local stage"
    : process.platform === "win32" && "Requires POSIX SIGTERM",
  timeout: 20_000,
};

function checkStage() {
  assert.ok(stage && stageSha256);
  const receipt = readFileSync(join(stage, "local-stage.json"));
  assert.equal(createHash("sha256").update(receipt).digest("hex"), stageSha256);
  return JSON.parse(receipt);
}

async function localServe(t, files, artifacts) {
  const root = mkdtempSync(join(tmpdir(), "watt-native-startup-"));
  const statePath = join(root, "state");
  const scratch = join(root, "scratch");
  let running;
  t.after(async () => {
    try {
      if (running) {
        running.child.kill("SIGKILL");
        await running.closed.catch(() => {});
      }
    } finally { rmSync(root, { force: true, recursive: true }); }
  });
  mkdirSync(scratch, { mode: 0o700 });

  const token = initialize(statePath);
  const state = openState(statePath);
  let owner;
  try {
    owner = state.database.prepare("SELECT id FROM watt_local_owner").get().id;
    assert.deepEqual(await commit(state.env.DB, owner, { revision: 0, directories: [], files, artifacts }),
      { revision: 1 });
  } finally { state.database.close(); }

  const reservation = createServer();
  reservation.listen(0, "127.0.0.1");
  await once(reservation, "listening");
  const { port } = reservation.address();
  await new Promise((resolve, reject) => reservation.close(error => error ? reject(error) : resolve()));
  const origin = "http://127.0.0.1:" + port;
  async function start(args, limit, expectedError) {
    const env = { ...process.env };
    if (limit === undefined) delete env[memoryKey];
    else env[memoryKey] = limit;
    const child = spawn(process.execPath, [serverFile, "serve", statePath, stage, String(port), ...args],
      { env, stdio: ["ignore", "pipe", "pipe"] });
    const closed = once(child, "close");
    running = { child, closed };
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", chunk => { stderr += chunk; });
    const lines = createInterface({ input: child.stdout });
    const first = await Promise.race([
      once(lines, "line", { signal: AbortSignal.timeout(8000) }).then(([line]) => line),
      closed,
    ]);
    if (expectedError) {
      assert.deepEqual(first, [1, null], stderr);
      assert.match(stderr, expectedError);
      running = undefined;
    } else assert.equal(first, "WATT Studio listening on " + origin, stderr);
  }
  async function stop() {
    assert.equal(running.child.kill("SIGTERM"), true);
    assert.deepEqual(await running.closed, [0, null]);
    running = undefined;
    assert.deepEqual(readdirSync(scratch), []);
  }
  async function send(path, body, headers = {}, method = "POST") {
    const response = await fetch(origin + path, {
      method,
      headers: { Origin: origin, "Content-Type": "application/json", Connection: "close", ...headers },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      signal: AbortSignal.timeout(5000),
    });
    assert.equal(response.status, 200, path);
    return { headers: response.headers, body: await response.json() };
  }

  async function signIn() {
    const login = await send("/api/local/sign-in", { token });
    const cookie = login.headers.get("set-cookie").split(";")[0];
    const session = () => send("/api/local/session", undefined, { Cookie: cookie }, "GET");
    const profile = (await session()).body.profile;
    const auth = { Cookie: cookie, "X-Watt-Studio": "1", "X-Watt-Profile": profile };
    return { session, profile, auth };
  }
  return { root, statePath, scratch, owner, start, stop, send, signIn };
}

test("local serve CLI opts into native execution and shuts down cleanly", options, async t => {
  assert.ok(stage && stageSha256 && executable && sha256, "The sealed stage and executable pins are required");
  assert.equal(checkStage().watt_sha256, sha256);
  const bytes = Buffer.from("0061736d010000000105016000017f03020100070801046d61696e00000a06010400412a0b", "hex");
  assert.equal(WebAssembly.validate(bytes), true);
  const artifacts = { "answer.wasm": bytes.toString("base64") };
  const { root, statePath, scratch, owner, start, stop, send, signIn } = await localServe(t, {}, artifacts);
  const configPath = join(root, "native.json");
  const fuel = 1_000;
  writeFileSync(configPath, JSON.stringify({
    executable, sha256, scratch, fuel, inputBytes: 64 * 1024, outputBytes: 4096,
    timeoutMs: 2000, active: 1, retained: 20,
  }), { mode: 0o600, flag: "wx" });
  await start([]);
  const { session, profile, auth } = await signIn();
  const run = () => send("/api/studio", { action: "shell", raw: "run answer.wasm", revision: 1 }, auth);
  const answer = { revision: 1, output: "42", passed: true };
  assert.deepEqual((await run()).body, answer);
  await stop();

  await start(["--native-config", configPath]);
  assert.equal((await session()).body.profile, profile);
  assert.deepEqual((await run()).body, {
    ...answer, executionProfile: { engine: "Wasmtime", version: "48.0.12", fuel, unit: "Wasmtime fuel" },
  });
  await stop();

  const reopened = openState(statePath);
  try {
    const disk = await snapshot(reopened.env.DB, owner);
    assert.equal(disk.revision, 1);
    assert.deepEqual(disk.artifacts, artifacts);
  } finally { reopened.database.close(); }
});

test("local serve CLI applies the operator memory grant across interpreter restarts", options, async t => {
  checkStage();
  const path = "grow.watt";
  const files = { [path]: '(module (memory 0) (func (export "main") (result i32) i32.const 1 memory.grow))' };
  const bytes = compile(loadStage(stage).modules.compiler, files, path);
  const artifacts = { "grow.wasm": Buffer.from(bytes).toString("base64") };
  const { statePath, owner, start, stop, send, signIn } = await localServe(t, files, artifacts);
  function stored() {
    const { database } = openState(statePath);
    try {
      return {
        head: database.prepare("SELECT revision,files FROM disks WHERE owner=?").get(owner),
        parts: database.prepare("SELECT path,body FROM disk_parts WHERE owner=? ORDER BY path").all(owner),
      };
    } finally { database.close(); }
  }
  const original = stored();
  assert.equal(original.head.revision, 1);
  await start([], "65536x", /WATT_STUDIO_PROGRAM_MEMORY_BYTES must be an integer from 1 to 4294967295/);
  assert.deepEqual(stored(), original);

  // Keep the session and disk fixed. Only the server process gets a new grant.
  let auth;
  for (const [limit, output] of [["65535", "-1"], ["65536", "0"], [undefined, "0"]]) {
    await start([], limit);
    auth ??= (await signIn()).auth;
    const forged = limit === "65535" ? { [memoryKey]: "65537" } : {};
    const headers = { ...auth, ...forged };
    const expected = { revision: 1, passed: true, output };
    const shell = { action: "shell", raw: "run grow.wasm", revision: 1, ...forged };
    assert.deepEqual((await send("/api/studio", shell, headers)).body, expected);
    const rpc = async args => (await send("/mcp", {
      jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "run", arguments: args },
    }, headers)).body;
    if (limit === "65535") assert.equal((await rpc({ path, ...forged })).error.code, -32602);
    const { result } = await rpc({ path });
    assert.equal(result.isError, false);
    assert.deepEqual(result.structuredContent, { ...expected, path });
    await stop();
    assert.deepEqual(stored(), original);
  }
});
