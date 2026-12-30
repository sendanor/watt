// Node 24, WABT and an existing, matching, private WATT Studio stage.
// WATT=/absolute/watt node scripts/check-thread-hosts.mjs /absolute/stage
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync as read, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { isAbsolute, join } from "node:path";
import { defaultHostEnv } from "./default-host-env.mjs";

const stage = process.argv[2], cli = process.env.WATT;
assert.ok(stage && cli && isAbsolute(stage) && isAbsolute(cli));
const digest = data => createHash("sha256").update(data).digest("hex");
const env = { ...defaultHostEnv, PATH: "/nonexistent" };
delete env.WATT_BUILD_CACHE_DIR;
delete env.WATT_TEST_CACHE_DIR;
const cwd = mkdtempSync(join(tmpdir(), "watt-064-"));
function command(exe, args, expected, options) {
  const child = spawnSync(exe, args, { cwd, timeout: 30000, ...options });
  if (child.error) throw child.error;
  assert.equal(child.status, expected, [exe, ...args].join(" ") + "\n" + child.stderr);
  return child;
}
try {
  const files = {};
  for (const name of ["compiler", "tools", "watt"]) {
    files[name + ".wasm"] = read(join(stage, "worker", name + ".wasm"));
  }
  for (const [name, shared, atomic] of [
    ["plain", false, false], ["shared", true, false],
    ["atomic", false, true], ["both", true, true],
  ]) {
    const prefix = atomic ? "i32.atomic." : "i32.";
    const input = '(module (memory 1 1' + (shared ? " shared" : "") +
      ') (func (export "main") (result i32) i32.const 0 i32.const 42 ' +
      prefix + "store i32.const 0 " + prefix + "load))\n";
    const args = ["-", "-o", "-"];
    if (shared || atomic) {
      const denied = command("wat2wasm", args, 1, { input });
      assert.match(denied.stderr.toString(), /shared|atomic|thread/i);
      args.unshift("--enable-threads");
    }
    const data = command("wat2wasm", args, 0, { input }).stdout;
    assert.equal(new WebAssembly.Instance(new WebAssembly.Module(data)).exports.main(), 42);
    files[name + ".wat"] = input;
    files[name + ".wasm"] = data;
    if (shared || atomic) files[name + "-bad.wat"] = input.replace(prefix + "store", prefix + "bad_store");
  }
  for (const [name, data] of Object.entries(files)) {
    writeFileSync(join(cwd, name), data);
    console.log(name, digest(data));
  }
  command(cli, ["disk", "create", "work", ...Object.keys(files)], 0, { env });
  const disk = () => read(join(cwd, "work"));
  const before = disk();
  const shell = (line, code, volume = "work") => {
    const args = ["run", "--shell", "--disk", volume, "watt.wasm", "--"];
    const { stdout, stderr } = command(cli, args, code, { env, input: line + "\n" });
    assert.ok(disk().equals(before), "work disk changed");
    console.log(JSON.stringify({ line, code, stdout: stdout.toString(), stderr: stderr.toString() }));
    return { stdout: stdout.toString(), stderr: stderr.toString() };
  };
  assert.equal(shell("run plain.wasm", 0).stdout, "42\n");
  for (const name of ["shared", "atomic", "both"]) {
    const { stdout, stderr } = shell("cp plain.wat copy.wat\ncat copy.wat\nrun " + name + ".wasm\nrun plain.wasm", 2);
    assert.equal(stdout, files["plain.wat"]);
    const denial = /WebAssembly threads must be enabled by a separate runtime profile/;
    assert.match(stderr, denial);
    // Keep the independent WABT binaries and the original disk untouched.
    // Validate the guest product separately before probing either refusal.
    writeFileSync(join(cwd, "build"), before);
    shell("build " + name + ".wat target.wasm", 0, "build");
    const product = command(cli, ["disk", "cat", "build", "target.wasm"], 0, { env }).stdout;
    writeFileSync(join(cwd, "target.wasm"), product);
    command("wasm-validate", ["--enable-threads", "target.wasm"], 0);
    command(cli, ["check", "target.wasm"], 0, { env });
    console.log(name + " guest", digest(product));
    const built = read(join(cwd, "build"));
    assert.match(shell("run target.wasm", 2, "build").stderr, denial);
    assert.deepEqual(read(join(cwd, "build")), built);
    const bad = name + "-bad.wat";
    const rejected = shell("build " + bad + " target.wasm", 2, "build");
    assert.deepEqual(read(join(cwd, "build")), built);
    assert.equal(rejected.stdout, "");
    const at = files[bad].indexOf(name === "shared" ? "i32.bad_store" : "i32.atomic.bad_store");
    assert.ok(at >= 0);
    assert.match(rejected.stderr, new RegExp("near byte " + at + "\\b"));
  }
  assert.equal(shell("run plain.wat\nrun plain.wasm", 0).stdout, "42\n42\n");
  console.log("PASS WATT-064 WATTLE read-only disk", digest(before), "CLI", digest(read(cli)));
} finally {
  rmSync(cwd, { force: true, recursive: true });
}
