import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { chmodSync, mkdtempSync, readdirSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { nativeJob } from "./job.mjs";
import { nativeRunAdapter, nativeRunResult } from "./native.mjs";
import { supervisedAdapter } from "./supervisor.mjs";

// One closed () -> i32 main. Keep the fixtures independent of a compiler.
function main(code) {
  const body = Buffer.from("00" + code + "0b", "hex");
  return Buffer.concat([Buffer.from("0061736d010000000105016000017f03020100070801046d61696e0000", "hex"),
    Buffer.from([10, body.length + 2, 1, body.length]), body]);
}

const request = new Request("http://127.0.0.1/api/studio");
const limits = { enabled: true, inputBytes: 64, outputBytes: 4096, timeoutMs: 2000, fuel: 1_000_000 };
const stamp = "observed-head";

// The service owns authentication and head comparison. Verify the exact
// handoff here and use real terminal receipts, including confirmed teardown.
function registry(admit) {
  return {
    async start(candidate, options, expected) {
      assert.equal(candidate, request);
      assert.equal(options.revision, 7);
      assert.equal(expected, stamp);
      assert.equal(options.writesWorkspace, false);
      await admit?.();
      const job = nativeJob("private", options.stopAndReap, options.canPublish);
      return { ...job, jobId: "private", completeResult: output => job.completeResult(options.revision, output) };
    },
  };
}

function directory(t) {
  const root = mkdtempSync(join(tmpdir(), "watt-profile-"));
  t.after(() => rmdirSync(root));
  return root;
}

test("only canonical i32 receipts pass and internal failure details stay private", () => {
  const failed = { passed: false, output: "Error: Native execution failed", errorCode: "host_error" };
  for (const output of ["", "42", "42\r\n", "42\n\n", " 42\n", "+42\n", "042\n", "-0\n",
    "2147483648\n", "-2147483649\n", "42\nprivate", null, 42]) {
    assert.deepEqual(nativeRunResult({ status: "succeeded", output }), failed);
  }
  assert.deepEqual(nativeRunResult({ status: "succeeded", output: "0\n" }), { passed: true, output: "0" });
  for (const reason of ["invalid_result", "authorization_changed", "teardown_unconfirmed", "/private/input.wasm"])
    assert.deepEqual(nativeRunResult({ status: "failed", reason, output: "42\n", jobId: "private" }), failed);
  assert.deepEqual(nativeRunResult(null), failed);
  assert.deepEqual(nativeRunResult({ status: "cancelled" }),
    { passed: false, output: "Error: Execution cancelled", errorCode: "cancelled" });
  assert.deepEqual(nativeRunResult({ status: "failed", reason: "deadline_exceeded" }),
    { passed: false, output: "Error: Execution deadline exceeded", errorCode: "timeout" });
});

test("require a matching stage and recheck the executable after asynchronous admission", async t => {
  const scratch = directory(t);
  const executable = join(scratch, "pin");
  // This inert file must never be launched.
  const sha256 = createHash("sha256").update("pin").digest("hex");
  writeFileSync(executable, "pin", { mode: 0o700 });
  const options = { ...limits, executable, sha256, stageSha256: sha256, scratch };
  try {
    for (const enabled of [undefined, false, 1, "true"])
      assert.throws(() => nativeRunAdapter({ ...options, enabled }), /enabled/);
    for (const stageSha256 of [undefined, "0".repeat(64)])
      assert.throws(() => nativeRunAdapter({ ...options, stageSha256 }), /stage/);
    for (const fuel of [undefined, 0, "1", 1.5, 1_000_001])
      assert.throws(() => nativeRunAdapter({ ...options, fuel }), /fuel/);
    const adapter = supervisedAdapter(nativeRunAdapter(options));
    const jobs = registry(() => chmodSync(executable, 0o500));
    const job = await adapter.start(jobs, request, 7, main("412a"), stamp);
    assert.equal(job.pid, null);
    assert.deepEqual(await job.closed, { confirmed: true, pid: null });
    assert.equal((await job.result).status, "failed");
    assert.equal(await adapter.shutdown(), true);
    assert.deepEqual(readdirSync(scratch), ["pin"]);
  } finally { unlinkSync(executable); }
});

const executable = process.env.WATT_NATIVE_TEST_EXECUTABLE;
const sha256 = process.env.WATT_NATIVE_TEST_SHA256;

test("classify the pinned CLI's reaped receipts and apply the tighter host or operator fuel", {
  skip: !executable && !sha256 && "Set WATT_NATIVE_TEST_EXECUTABLE and WATT_NATIVE_TEST_SHA256",
  timeout: 10000,
}, async t => {
  const scratch = directory(t);
  const options = { ...limits, executable, sha256, stageSha256: sha256, scratch };
  const saved = process.env.WATT_RUN_FUEL;
  async function run(adapter, code, admit) {
    const job = await adapter.start(registry(admit), request, 7, main(code), stamp);
    const receipt = await job.result;
    assert.ok(job.pid);
    assert.equal((await job.closed).confirmed, true);
    assert.deepEqual(readdirSync(scratch), []);
    return nativeRunResult(receipt);
  }
  try {
    const adapter = nativeRunAdapter(options);
    for (const [code, output] of [["412a", "42"], ["418080808078", "-2147483648"], ["41ffffffff07", "2147483647"]])
      assert.deepEqual(await run(adapter, code), { passed: true, output });
    assert.deepEqual(await run(adapter, "00"),
      { passed: false, output: "Error: WebAssembly trap", errorCode: "wasm_trap" });
    const exhausted = { passed: false, output: "Error: Fuel exhausted", errorCode: "fuel_exhausted" };
    const tiny = nativeRunAdapter({ ...options, fuel: 1 });
    assert.deepEqual(await run(tiny, "412a41016a"), exhausted);
    assert.deepEqual(await run(adapter, "412a41016a", () => { process.env.WATT_RUN_FUEL = "1"; }), exhausted);
    const clamped = nativeRunAdapter(options);
    assert.ok(Object.isFrozen(clamped.profile));
    assert.deepEqual(clamped.profile, { engine: "Wasmtime", version: "48.0.12", fuel: 1, unit: "Wasmtime fuel" });
  } finally {
    if (saved === undefined) delete process.env.WATT_RUN_FUEL;
    else process.env.WATT_RUN_FUEL = saved;
  }
});
