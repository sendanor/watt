// Compare engine fuel boundaries on one fixed, import-free program.
// This checks the engines directly. Public run authorization, cancellation and
// the operator's selected profile need separate service tests.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, createReadStream, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { sha, stageFile } from "./ui/integrity.mjs";
import { invoke } from "../site/worker/wasm.mjs";

const { WATT_NATIVE_TEST_EXECUTABLE: cli, WATT_NATIVE_TEST_SHA256: cliPin,
  WATT_NATIVE_TEST_STAGE: stage, WATT_NATIVE_TEST_STAGE_SHA256: stagePin } = process.env;

async function checkCLI() {
  const digest = createHash("sha256");
  for await (const chunk of createReadStream(cli)) digest.update(chunk);
  assert.equal(digest.digest("hex"), cliPin, "Unexpected native executable");
}

function checkedRuntime() {
  const seal = stageFile(join(stage, "local-stage.json"));
  assert.equal(sha(seal), stagePin, "Unexpected Studio stage");
  const manifest = JSON.parse(seal);
  assert.equal(manifest.version, 2);
  assert.equal(manifest.watt_sha256, cliPin, "Stage and native executable must match");
  for (const file of ["worker/wasm.mjs", "worker/policy.mjs"]) {
    const source = stageFile(fileURLToPath(new URL("../site/" + file, import.meta.url)));
    assert.equal(sha(source), manifest.inputs[file].sha256, file);
  }
  const bytes = stageFile(join(stage, "worker/runtime.wasm"));
  assert.equal(sha(bytes), manifest.files["worker/runtime.wasm"]);
  return new WebAssembly.Module(bytes);
}

// Changing this sequence changes fuel consumption. The four counts describe
// this loop only. They are not a conversion between engine units.
function program(count) {
  return `;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT

(module
  (func (export "main") (result i32) (local $n i32)
    i32.const ${count} local.set $n
    loop $again
      local.get $n i32.const 1 i32.sub local.tee $n br_if $again
    end
    i32.const 42))
`;
}

test("closed i32 loop preserves both engine-specific fuel boundaries", async t => {
  assert.ok(cli && stage && isAbsolute(cli) && isAbsolute(stage), "Set absolute native and stage paths");
  assert.match(cliPin, /^[0-9a-f]{64}$/);
  assert.match(stagePin, /^[0-9a-f]{64}$/);
  const runtime = checkedRuntime();
  await checkCLI();
  const cwd = mkdtempSync(join(tmpdir(), "watt-fuel-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  // Use the ordinary engine defaults with no ambient grants, fuel overrides
  // or caches. Each invocation gets a fresh store and the same binary.
  function command(...args) {
    const child = spawnSync(cli, args, {
      cwd, env: { HOME: cwd, TMPDIR: cwd, LC_ALL: "C", RAYON_NUM_THREADS: "1" },
      encoding: "utf8", timeout: 5000, killSignal: "SIGKILL", maxBuffer: 4096,
    });
    assert.ifError(child.error);
    assert.equal(child.signal, null);
    return child;
  }
  for (const [count, nativeOK, wasmiOK] of [
    [200000, true, true], [200001, false, true],
    [999998, false, true], [999999, false, false],
  ]) {
    const source = count + ".wat", name = count + ".wasm";
    writeFileSync(join(cwd, source), program(count), { flag: "wx" });
    const built = command("build", source, "--no-cache", "-o", name);
    assert.equal(built.status, 0, built.stderr);
    chmodSync(join(cwd, name), 0o600);
    const bytes = stageFile(join(cwd, name));
    assert.ok(WebAssembly.validate(bytes));
    const native = command("run", name);
    assert.equal(native.status, nativeOK ? 0 : 2);
    assert.equal(native.stdout, nativeOK ? "42\n" : "");
    if (nativeOK) assert.equal(native.stderr, "");
    else assert.equal(native.stderr,
      "error: all fuel consumed by WebAssembly (fuel limit 1000000, set WATT_RUN_FUEL on the host)\n" +
      "Try 'watt run --help' for usage and an example.\n");
    assert.deepEqual(stageFile(join(cwd, name)), bytes);
    const expected = wasmiOK ? "42" : "Error: all fuel consumed by WebAssembly";
    assert.equal(invoke(runtime, bytes), expected);
    assert.equal(invoke(runtime, bytes, undefined, ["main"]), expected);
    t.diagnostic(`steps=${count} sha256=${sha(bytes)} native=${native.status} wasmi=${expected}`);
  }
  await checkCLI();
});
