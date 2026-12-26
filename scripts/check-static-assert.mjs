// Run the same assertions through the native CLI and WATTLE. Expected
// scalar results are from the independent WABT/V8 fixture.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { defaultHostEnv } from "./default-host-env.mjs";

const cli = resolve(process.env.WATT || "target/debug/watt");
const modules = ["watt.wasm", "source.wasm", "compiler.wasm"];
assert.equal(process.argv.length, modules.length + 2, "Supply the shell, source and compiler modules");
const work = mkdtempSync(join(tmpdir(), "watt-static-assert-"));
const scalars = readFileSync(new URL("../tests/static-assert-scalars.wat.txt", import.meta.url), "utf8");
const layout = `(module
  ;; 16° 🛶
  (static_assert (i32.eq (sizeof $Coast) (i32.const 512)))
  (record $Coast (size 512) (field $bores (readonly i64) offset=472))
  (static_assert (i32.eq (alignof $Coast) (i32.const 8)))
  (static_assert (i32.eq (offsetof $Coast $bores) (i32.const 472)))
  (func (export "probe") (result i32) (offsetof $Coast $bores)))
`.replaceAll("\n", "\r\n");

function noAssertions(text) {
  return text.replace(/^ +\(static_assert[^\n]*\n/gm, "");
}

const cases = {
  "layout.watt": layout,
  "layout-bare.watt": noAssertions(layout),
  "scalars.watt": scalars,
  "scalars-bare.watt": noAssertions(scalars),
};
const limits = "(module\n  ;; UTF-8 λ🛶\n  (static_assert (i32.eqz (i32.add (i32.const 0xffffffff) (i32.const 1))))\n";
cases["limits.watt"] = limits +
  "  (static_assert (i64.eq (i64.rem_s (i64.const -9223372036854775808) (i64.const -1)) (i64.const 0)))\n" +
  "  (static_assert (i32.eqz (i32.trunc_f32_u (f32.const -0.5))))\n" +
  "  (static_assert (i32.eq (i32.reinterpret_f32 (f32.div (f32.const 0) (f32.const 0))) (i32.const 0x7fc00000))))\n";
const reject = [
  ["changed", layout.replace("offset=472", "offset=480"), "STATIC_ASSERT_FALSE", "(static_assert (i32.eq (offsetof"],
  ["local", limits + "  (static_assert (local.get 0)))", "STATIC_ASSERT_NON_CONSTANT", "local.get"],
  ["wrong-type", limits + "  (static_assert (i64.const 1)))", "TYPE_MISMATCH", "i64.const"],
  ["division-overflow", limits + "  (static_assert (i32.div_s (i32.const -2147483648) (i32.const -1))))", "STATIC_ASSERT_TRAP", "i32.div_s"],
  ["unsigned-trunc", limits + "  (static_assert (i32.trunc_f64_u (f64.const -1))))", "STATIC_ASSERT_TRAP", "i32.trunc_f64_u"],
  ["bare-condition", limits + "  (static_assert 1))", "STATIC_ASSERT_NON_CONSTANT", "1))"],
];
for (const [file, text] of reject) cases[file + ".watt"] = text;

function run(args, status = 0) {
  const result = spawnSync(cli, args, { cwd: work, env: defaultHostEnv, timeout: 120000 });
  if (result.error) throw result.error;
  assert.equal(result.status, status, result.stderr.toString());
  return result;
}

try {
  modules.forEach((name, i) => copyFileSync(process.argv[i + 2], join(work, name)));
  for (const [file, source] of Object.entries(cases)) writeFileSync(join(work, file), source);
  run(["disk", "create", "work.disk", ...modules, ...Object.keys(cases)]);
  const shell = ["run", "--shell", "--disk", "work.disk", "watt.wasm", "--"];
  for (const prefix of [[], shell]) {
    const compile = (name, output) => run([...prefix, "build", name + ".watt", "-o", output]);
    const artifact = file => prefix.length
      ? run(["disk", "cat", "work.disk", file]).stdout
      : readFileSync(join(work, file));
    for (const [name, expected] of [["scalars", 42], ["layout", 472]]) {
      compile(name, "result.wasm");
      compile(name + "-bare", "bare.wasm");
      const code = artifact("result.wasm");
      assert.deepEqual(code, artifact("bare.wasm"));
      const { instance } = await WebAssembly.instantiate(code);
      assert.equal(instance.exports.probe(), expected);
    }
    run([...prefix, "check", "limits.watt"]);
    const original = artifact("result.wasm");
    for (const [file, source, code, token] of reject) {
      const expected = Buffer.from(source).lastIndexOf(token);
      assert.ok(expected >= 0);
      for (const args of [["check", file + ".watt"], ["build", file + ".watt", "-o", "result.wasm"]]) {
        const { stdout, stderr } = run([...prefix, ...args], 2);
        const diagnostic = stderr.toString();
        assert.equal(stdout.length, 0);
        assert.match(diagnostic, new RegExp(code));
        assert.match(diagnostic, new RegExp("near byte " + expected + "\\b"));
        assert.doesNotMatch(diagnostic, /backtrace/);
      }
      assert.deepEqual(artifact("result.wasm"), original);
    }
  }
  console.log("Static assertions preserve production bytes, scalar results and original diagnostics.");
} finally {
  rmSync(work, { recursive: true, force: true });
}
