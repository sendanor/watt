// Node 24, WABT and the matching ordinary and operator binaries. All cache writes stay in a private temporary directory.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, mkdirSync, readFileSync as read, writeFileSync, readdirSync, rmSync, statSync } from "node:fs";
import { join, isAbsolute } from "node:path";
import { tmpdir } from "node:os";
import { defaultHostEnv } from "./default-host-env.mjs";

const [watt, operator] = process.argv.slice(2);
assert.ok(isAbsolute(watt) && isAbsolute(operator) && watt !== operator);
const fixture = file => read(new URL("../" + file, import.meta.url), "utf8");
const hash = data => createHash("sha256").update(data).digest("hex");
const selected = ["--wasm-profile", "relaxed-simd"];
const identity = fixture("examples/proof/identity.wat").split(";;")[0].trim();
const [module] = fixture("tests/references/disabled.txt").split("\n").filter(x => x.includes("relaxed_swizzle"));
const body = module.slice(module.indexOf("v128.const"), -2);
const suite = input => '(module (import "target" "identity" (func $id (param i32) (result i32)))' +
  ' (func (export "test_id") (result i32) ' + input + ' call $id i32.const 42 i32.eq))';
function assemble(input) {
  const args = [...(input.includes(".relaxed_") ? ["--enable-relaxed-simd"] : []), "-", "-o", "-"];
  const run = spawnSync("wat2wasm", args, { input, timeout: 10000 });
  assert.equal(run.status, 0, String(run.error ?? run.stderr));
  return run.stdout;
}
const scalar = assemble(identity);
const relaxed = assemble(identity.slice(0, -1) + module.slice("(module".length));
const tests = assemble(suite("i32.const 42"));
const vectorTests = assemble(suite(body));
const exports = bytes => new WebAssembly.Instance(new WebAssembly.Module(bytes), { target: { identity: x => x } }).exports;
assert.equal(exports(relaxed).identity(42), 42);
assert.equal(exports(vectorTests).test_id(), 1);
console.log({ watt: hash(read(watt)), operator: hash(read(operator)), scalar: hash(scalar), relaxed: hash(relaxed), vectorTests: hash(vectorTests) });

const root = mkdtempSync(join(tmpdir(), "watt-068-cache-"));
const cwd = join(root, "project"), cache = join(root, "cache");
const env = { ...defaultHostEnv, WATT_TEST_CACHE_DIR: cache, PATH: "/nonexistent" };
delete env.WATT_BUILD_CACHE_DIR;
delete env.WATT_TEST_CACHE_BYTES;
const put = (file, data) => writeFileSync(join(cwd, file), data);
const json = file => JSON.parse(read(join(cwd, file)));
const words = text => text.split(" ");
const test = "test suite.wasm --target target.wasm";
const report = test + " --report tests.json";
const prove = "prove target.wasm --claims contracts.watt -o cert --report proof.json";
const verify = "verify target.wasm --claims contracts.watt --certificate cert --json";
const bench = "bench target.wasm --suite bench.watt --iterations 1 --samples 3 --report history";
const replay = "bench --recheck history --max-ns 9007199254740991 --report replay --json";
const pass = "PASS test_id (1)\n";
function cli(args, status, diagnostic, binary = watt) {
  const run = spawnSync(binary, args, { cwd, env, encoding: "utf8", timeout: 30000 });
  if (run.error) throw run.error;
  const { stdout, stderr } = run;
  console.log(binary === watt ? "ordinary" : "companion", args.join(" "), run.status, stderr.trim(), stdout.trim().slice(0, 100));
  assert.equal(run.status, status);
  if (diagnostic) assert.match(stderr, diagnostic);
  if (status === 2) {
    assert.equal(stdout, "");
    assert.doesNotMatch(stderr, /test cache: (hit|miss|verified)/);
  }
  return stdout;
}
try {
  mkdirSync(cwd); mkdirSync(cache, {mode: 0o700});
  put("contracts.watt", fixture("examples/proof/identity-spec.watt"));
  put("bench.watt", fixture("examples/measure/square-bench.watt").replaceAll("$square", "$identity")
    .replace("expect 1764", "expect 42").replace("expect 1849", "expect 43"));
  put("target.wasm", scalar); put("suite.wasm", tests);
  assert.equal(cli(words(test), 0, /test cache: miss/), pass);
  assert.equal(cli(words(test + " --verify-cache"), 0, /test cache: verified/), pass);
  assert.equal(cli(words(report), 0), pass);
  assert.equal(json("tests.json").run.passed, true);
  cli(words(prove), 0);
  assert.equal(json("proof.json").accepted, true);
  cli(words(bench), 0);
  const old = json("history"), replayed = JSON.parse(cli(words(replay), 0));
  assert.deepEqual(old.runtime.map(row => row.result), [42, 43]);
  assert.equal(replayed.passed, true);
  assert.equal(old.target_sha256, hash(scalar));
  const observations = r => r.runtime.map(({name,result,checksum,samples_ns_per_op}) => [name,result,checksum,samples_ns_per_op]);
  assert.deepEqual(observations(replayed), observations(old));
  const records = () => Object.fromEntries(readdirSync(root, {recursive:true}).sort().flatMap(name => {
    const path = join(root, name), stat = statSync(path, {bigint: true});
    if (stat.isDirectory() || /^project\/(suite|target)\.wasm$/.test(name)) return [];
    return [[name, [hash(read(path)), stat.ino, stat.mtimeNs]]];
  }));
  const before = records();
  assert.equal(Object.keys(before).filter(key => key.endsWith(".entry")).length, 1);
  const intact = () => assert.deepEqual(records(), before);

  // The disabled operation occurs first in the suite, then outside the
  // claimed target function. The paths, binding and scalar result stay fixed.
  for (const [cases, target, flag] of [[vectorTests, scalar, " --verify-cache"], [tests, relaxed, ""], [tests, relaxed, " --verify-cache"]]) {
    put("suite.wasm", cases); put("target.wasm", target);
    cli(words(test + flag), 2, /test cache: bypass \(suite or target is outside the deterministic profile\)[\s\S]*relaxed SIMD/);
    intact();
  }
  assert.equal(cli(["run", "target.wasm", ...selected], 0, null, operator), "42\n");
  intact();
  for (const request of [report, bench]) {
    cli(words(request), 2, /relaxed SIMD/);
    intact();
  }
  // An unsupported proof is an unknown finding (exit 1). Do not ask prove
  // to write that finding over the valid certificate under test.
  const empty = "unsupported.cert";
  for (const args of [words(verify), ["prove", "target.wasm", "--claims", "contracts.watt", "-o", empty, "--json"]]) {
    const unknown = JSON.parse(cli(args, 1));
    assert.equal(unknown.accepted, false);
    assert.equal(unknown.claims.length, 1);
    assert.equal(unknown.claims[0].status, "unknown");
    assert.match(unknown.claims[0].reason, /unsupported C0 feature/);
    assert.equal(unknown.claims[0].artifact_sha256, hash(relaxed));
    if (args[0] === "prove") {
      assert.deepEqual(json(empty), { scope:"wasm", entries:[] });
      rmSync(join(cwd, empty));
    }
    intact();
  }
  for (const request of [test + " --verify-cache", report, prove, verify, bench, replay]) {
    const args = words(request);
    args.splice(args[1] === "--recheck" ? 3 : 2, 0, ...selected);
    cli(args, 2, /unexpected argument "?--wasm-profile/);
    intact();
    cli(args, 2, /expected a native run or profile with an explicit operator profile/, operator);
    intact();
  }
  put("target.wasm", scalar);
  assert.equal(cli(words(test), 0, /test cache: hit/), pass);
  assert.equal(JSON.parse(cli(words(verify), 0)).accepted, true);
  intact();
  console.log("PASS WATT-068 preserved", Object.fromEntries(Object.entries(before).map(([name, [digest]]) => [name, digest])));
} finally {
  rmSync(root, { recursive:true, force:true });
}
