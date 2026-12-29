// Node 24 and a matching private stage. Run only the ordinary native WATTLE shell.
// WATT=/absolute/watt node scripts/check-gc-hosts.mjs /absolute/stage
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

// WABT 1.0.41 lacks these instructions. Encode a single () -> i32 export
// independently of both WATT compilers. An optional heap type occupies slot 0.
function vector(bytes) {
  assert.ok(bytes.length < 128);
  return [bytes.length, ...bytes];
}
function binary({ heap = [], locals = [0], ops }) {
  const signature = heap.length ? 1 : 0;
  const body = vector([...locals, ...ops, 0x0b]);
  return Buffer.from([
    0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    1, ...vector([signature + 1, ...heap, 0x60, 0, 1, 0x7f]),
    3, ...vector([1, signature]),
    7, ...vector([1, ...vector(Buffer.from("main")), 0, 0]),
    10, ...vector([1, ...body]),
  ]);
}
const plain = {
  source: '(module (func (export "main") (result i32) i32.const 42))\n',
  ops: [0x41, 42],
};
const denied = {
  i31: {
    source: '(module (; λ ;) (func (export "main") (result i32) i32.const 42 ref.i31 i31.get_s))\n',
    token: "ref.i31",
    reason: /gc support is not enabled/,
    ops: [0x41, 42, 0xfb, 0x1c, 0xfb, 0x1d],
  },
  struct: {
    source: '(module (type $S (struct (field i32))) (func (export "main") (result i32) ' +
      'i32.const 42 struct.new $S struct.get $S 0))\n',
    token: "(type $S",
    reason: /struct indexed types not supported without the gc feature/,
    heap: [0x5f, 1, 0x7f, 0],
    ops: [0x41, 42, 0xfb, 0, 0, 0xfb, 2, 0, 0],
  },
  array: {
    source: '(module (type $A (array (mut i32))) (func (export "main") (result i32) ' +
      '(local (ref null $A)) i32.const 1 array.new_default $A local.tee 0 ' +
      'i32.const 0 i32.const 42 array.set $A local.get 0 i32.const 0 array.get $A))\n',
    token: "(type $A",
    reason: /array indexed types not supported without the gc feature/,
    heap: [0x5e, 0x7f, 1],
    locals: [1, 1, 0x63, 0],
    ops: [0x41, 1, 0xfb, 7, 0, 0x22, 0,
      0x41, 0, 0x41, 42, 0xfb, 0x0e, 0, 0x20, 0, 0x41, 0, 0xfb, 0x0b, 0],
  },
};

const cwd = mkdtempSync(join(tmpdir(), "watt-067-"));
function command(args, expected, input) {
  const result = spawnSync(cli, args, { cwd, env, input, timeout: 30000 });
  if (result.error) throw result.error;
  assert.equal(result.status, expected, args.join(" ") + "\n" + result.stderr);
  return result;
}
try {
  const files = {};
  for (const name of ["compiler.wasm", "tools.wasm", "watt.wasm"]) {
    files[name] = read(join(stage, "worker", name));
  }
  for (const [name, fixture] of Object.entries({ plain, ...denied })) {
    const bytes = binary(fixture);
    const value = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.main();
    assert.equal(value, 42, name);
    console.log("V8", name, value);
    files[name + ".wat"] = fixture.source;
    files[name + ".wasm"] = bytes;
  }
  for (const [name, data] of Object.entries(files)) {
    writeFileSync(join(cwd, name), data);
    console.log(name, digest(data));
  }
  command(["disk", "create", "work", ...Object.keys(files)], 0);
  const disk = () => read(join(cwd, "work"));
  const before = disk();
  const shell = (line, code, output) => {
    const args = ["run", "--shell", "--disk", "work", "watt.wasm", "--"];
    const { stdout, stderr } = command(args, code, line + "\n");
    console.log(JSON.stringify({ line, code, stdout: stdout.toString(), stderr: stderr.toString() }));
    assert.equal(stdout.toString(), output);
    assert.ok(disk().equals(before), "work disk changed");
    return stderr.toString();
  };
  shell("run plain.wasm", 0, "42\n");
  for (const [name, { source, token, reason }] of Object.entries(denied)) {
    // First observe a staged write. The failed child must stop the session
    // before the final scalar command and roll back the temporary copy.
    const raw = shell("cp plain.wat pending.wat\ncat pending.wat\nrun " +
      name + ".wasm\nrun plain.wasm", 2, plain.source);
    assert.match(raw, reason);
    const refusal = shell("build " + name + ".wat plain.wasm", 2, "");
    const offset = Buffer.from(source).indexOf(token);
    assert.ok(offset >= 0);
    assert.match(refusal, new RegExp("near byte " + offset + "\\b"));
    const saved = command(["disk", "cat", "work", "plain.wasm"], 0).stdout;
    assert.deepEqual(saved, files["plain.wasm"]);
  }
  shell("run plain.wat\nrun plain.wasm", 0, "42\n42\n");
  console.log("PASS WATT-067 WATTLE read-only disk", digest(before), "CLI", digest(read(cli)));
} finally {
  rmSync(cwd, { force: true, recursive: true });
}
