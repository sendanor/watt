import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, linkSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { readNativeConfig } from "./native-config.mjs";

const server = fileURLToPath(new URL("server.mjs", import.meta.url));

test("native settings require one private file and a complete explicit policy", t => {
  const dir = mkdtempSync(join(tmpdir(), "studio-settings-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, "host.json");
  const config = {
    executable: join(dir, "watt"), scratch: join(dir, "host:42"), sha256: "a".repeat(64),
    timeoutMs: 1200, inputBytes: 12345, outputBytes: 1000, fuel: 1_000_000, active: 3, retained: 17,
  };
  const write = data => writeFileSync(file, data, { mode: 0o600 });
  const json = JSON.stringify(config);
  write(json);
  assert.deepEqual(readNativeConfig(file), { ...config, enabled: true });
  for (const key of Object.keys(config)) {
    write(JSON.stringify({ ...config, [key]: undefined }));
    assert.throws(() => readNativeConfig(file), /Invalid local native/);
  }
  for (const overrides of [
    { enabled: false }, { args: [] }, { scratch: "." }, { executable: "watt" },
    { sha256: "x".repeat(64) }, { timeoutMs: 2147483648 }, { fuel: 1_000_001 },
    { active: 0 }, { retained: "3" }, { inputBytes: 1.5 }, { outputBytes: Number.MAX_SAFE_INTEGER + 1 },
  ]) {
    write(JSON.stringify({ ...config, ...overrides }));
    assert.throws(() => readNativeConfig(file), /Invalid local native/);
  }
  for (const bad of [json.replace("{", '{"f\\u0075el":42,'), "null", Buffer.from([255]), "{"]) {
    write(bad);
    assert.throws(() => readNativeConfig(file), /Invalid local native/);
  }
  write(json);
  chmodSync(file, 0o644);
  assert.throws(() => readNativeConfig(file), /owner-only/);
  chmodSync(file, 0o600);
  symlinkSync(file, file + ".alias");
  assert.throws(() => readNativeConfig(file + ".alias"), /private file/);
  linkSync(file, file + ".other");
  assert.throws(() => readNativeConfig(file), /private file/);
});

test("serve rejects missing, misspelled or duplicated options before opening a listener", () => {
  for (const args of [
    ["--native-config"], ["--native", "config"], ["--native-config", "a", "--native-config", "b"],
  ]) {
    const child = spawnSync(process.execPath, [server, "serve", "state", "stage", "8787", ...args],
      { timeout: 5000, encoding: "utf8" });
    assert.equal(child.status, 1);
    assert.match(child.stderr, /Usage: node .*--native-config FILE/);
    assert.equal(child.stdout, "");
  }
});
