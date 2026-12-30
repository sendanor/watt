// @copyright 2026 Sendanor <info@sendanor.fi>
// @license MIT
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";

// Actual C1-emitted reference binaries, not a reconstruction or a mock
// interpreter. Compiler source SHA e75fdd4459cbcf5ca5dc06681f94cc9416c7f352b53104629cb54c9e8da36bf5
// (WATT-065 7a517d8/9eea011). Keep the original text and byte identities.
// Separate source tests exercise the staged compiler without an override.
const fixtures = {
  access: {
    source: "tests/memory64/access.wat.txt",
    sourceSha: "35984abd9904ee4f5e4e2d2133cb496fdbee2b7f0acdc20e14ebc93a30dfd19e",
    wasmSha: "032a9c40c9cf562e5175b22a8f6dda50e8068f649a527fdfdeb5eecf7c19e2b5",
    hex: "0061736d01000000019580808000056000017f6000017e60017e017e60017e006000000386808080000500010203040584808080000105010207ac80808000060562797465730200046d61696e000005706167657300010467726f770002046564676500030366617200040ad080808000059480808000004209420028000541026a3a000042092d00000b8480808000003f000b868080800000200040000b8a8080800000200041b4243b00010b8e8080800000420541ff013a0080808080100b0b8e80808000010042050b848080800028000000",
  },
  mixed: {
    source: "tests/memory64/mixed.wat.txt",
    sourceSha: "609e4691af819a82445f733393a8de73f76f1d936610e7f6a618081c7e12dbe1",
    wasmSha: "d37cd9fce116e878d347cf85157fffbcf61b4c1a1092101d8c81e0716747d9f6",
    hex: "0061736d01000000019880808000066000017f6000006000027f7e6000027f7e600000600000038780808000060001020304050587808080000201010205010207cb808080000805736d616c6c020004776964650201046d61696e0000057061746368000105706167657300020467726f77000309626164536f7572636500040e62616444657374696e6174696f6e00050c8180808000030a908180800006a28080800000420a41054101fc0a0100410a42054101fc0a0001410a2d0000420a2d4001006a0b9f8080800000420c41004102fc080201420e420c4202fc0a0101421041074202fc0b010b8680808000003f003f010b8a808080000041014000420140010b908080800000410a4280808080104101fc0a00010b90808080000042808080801041054101fc0a01000b0b9e80808000030041050b818080800011020142050b818080800019018280808000aabb",
  },
  memory32: {
    source: "tests/multi-memory/scalar.wat.txt",
    sourceSha: "66d9b7c6217ff50eb66e27027bcb0d8ecb24cf28e4789ceea5ed7b020c64259d",
    wasmSha: "42a5b140e3a05ae2c00321fd0ad1f0a42dffd0bcfee53873e084007fd4b0920f",
    hex: "0061736d010000000105016000017f030201000504010101010710020562797465730200046d61696e00000a160114004109410028000541026a3a000041092d00000b0b0a010041050b0428000000",
  },
};
const sha = bytes => createHash("sha256").update(bytes).digest("hex");

// The MCP run schema is source-only. Its existing one-shot compiler override
// can return the exact pinned raw binary to the same interpreter. This
// deterministic fixture is only a transport test, not a compiler-parity
// claim; it uses the standard candidate output grant result.wasm.
function transportCompiler(bytes) {
  const payload = [...bytes].map(value => "\\" + value.toString(16).padStart(2, "0")).join("");
  return `(module
    (import "wasi_snapshot_preview1" "path_open" (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_close" (func $close (param i32) (result i32)))
    (memory (export "memory") 1)
    (data (i32.const 64) "result.wasm")
    (data (i32.const 128) "${payload}")
    (func (export "_start")
      (if (call $open (i32.const 3) (i32.const 0) (i32.const 64) (i32.const 11)
            (i32.const 9) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 0))
        (then unreachable))
      (i32.store (i32.const 8) (i32.const 128))
      (i32.store (i32.const 12) (i32.const ${bytes.length}))
      (if (call $write (i32.load (i32.const 0)) (i32.const 8) (i32.const 1) (i32.const 16))
        (then unreachable))
      (if (call $close (i32.load (i32.const 0))) (then unreachable))))`;
}

export function memory64Tests({ test, env, post, rpc, tool, commit, storedDisk, encode }) {
  test("Studio raw memory64 and MCP source output share width, traps and one byte grant", async () => {
    const owner = "memory64-raw-profile";
    const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
    const files = {}, artifacts = {};
    for (const [name, fixture] of Object.entries(fixtures)) {
      const source = readFileSync(fixture.source);
      const bytes = Buffer.from(fixture.hex, "hex");
      assert.equal(sha(source), fixture.sourceSha);
      assert.equal(sha(bytes), fixture.wasmSha);
      files[name + ".wat"] = source.toString("utf8");
      artifacts[name + ".wasm"] = encode(bytes);
      if (name !== "memory32") files[name + "-compiler.wat"] = transportCompiler(bytes);
    }
    await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts });
    const before = storedDisk(owner);
    async function parity(name, call, expected) {
      const shell = await post({ action: "shell", raw: "run " + name + ".wasm " + call, revision: 1 }, owner);
      const args = { path: name + ".wat", call };
      if (name !== "memory32") args.compiler = name + "-compiler.wat";
      const mcp = await tool("run", args, owner);
      assert.ok(mcp?.structuredContent, JSON.stringify(mcp));
      if (typeof expected === "string") {
        assert.deepEqual(shell, { revision: 1, passed: true, output: expected });
        assert.equal(mcp.isError, false);
        assert.equal(mcp.structuredContent.revision, 1);
        assert.equal(mcp.structuredContent.output, expected);
      } else {
        assert.equal(shell.passed, false, JSON.stringify(shell));
        assert.equal(mcp.isError, true);
        assert.match(shell.output, expected);
        assert.equal(mcp.structuredContent.output, shell.output);
      }
      assert.deepEqual(storedDisk(owner), before);
    }
    // A saved binary is not an MCP source path. Do not silently add an
    // artifact route while exercising the authorised compiler override.
    const rejected = await rpc("tools/call", { name: "run", arguments: { path: "access.wasm" } }, owner);
    assert.equal(rejected.result.isError, true);
    assert.match(rejected.result.content[0].text, /relative \.watt or \.wat path/);
    assert.equal(Object.hasOwn(env, key), false);
    try {
      await parity("memory32", "main", "42");
      await parity("access", "main", "42");
      await parity("mixed", "main", "42");
      await parity("access", "far", /^Error:.*bound/i);
      env[key] = "65536";
      await parity("access", "grow 1", "-1");
      env[key] = "131072";
      await parity("access", "grow 1", "1");
      env[key] = "131071";
      await parity("mixed", "main", /^Error:.*memor/i);
      env[key] = "196608";
      await parity("mixed", "grow", "1 -1");
      env[key] = "262144";
      await parity("mixed", "grow", "1 1");
    } finally {
      delete env[key];
    }
    assert.deepEqual(storedDisk(owner), before);
  });

  // WABT 1.0.41 validates the small table64 fixture with --enable-memory64.
  // Its overflow fixture is encoded with --no-check solely as a negative
  // outer wasm32 instance control (no actual large table is allocated).
  test("Studio raw table64 keeps the existing range traps and wasm32 overflow denial", async () => {
    const owner = "table64-raw-profile";
    const artifacts = {};
    for (const fixture of [
      { name: "table64", source: "tests/memory64/table64.wat.txt",
        sourceSha: "9c69f349ab7ade25cd4996ab7f9dd144cb99709f6b8d183d9a4c99687c502bec",
        wasmSha: "68d6636b128aa683ccadbda62059ee5789ef5bc35b5590f21d9e80f2f800be3b",
        hex: "0061736d010000000109026000017f6000017e0305040000010104050170050102071c04046d61696e00000366617200010467726f770002046875676500030a32040a0042002500d141296a0b0d0042808080801025001a412a0b0900d0704201fc0f000b0d00d070428080808010fc0f000b" },
      { name: "table64-overflow", source: "tests/memory64/table64-overflow.wat.txt",
        sourceSha: "cf5604c5e6ff895a9cf1da895bba85e6b1be39f00aed3df674e6fc8a3a67b608",
        wasmSha: "cc9ce17d1fd3781e23893e66c22447f03204658e3d0bd444d1014050917ae1e8",
        hex: "0061736d010000000105016000017f030201000409017005008080808010070801046d61696e00000a06010400412a0b" }
    ]) {
      const bytes = Buffer.from(fixture.hex, "hex");
      assert.equal(sha(readFileSync(fixture.source)), fixture.sourceSha);
      assert.equal(sha(bytes), fixture.wasmSha);
      artifacts[fixture.name + ".wasm"] = encode(bytes);
    }
    await commit(env.DB, owner, { revision: 0, directories: [], files: {}, artifacts });
    const before = storedDisk(owner);
    for (const [command, passed, expected] of [
      ["run table64.wasm", true, "42"],
      ["run table64.wasm grow", true, "1"],
      ["run table64.wasm huge", true, "-1"],
      ["run table64.wasm far", false, "Error: undefined element: out of bounds table access"],
      ["run table64-overflow.wasm", false, "Error: failed to instantiate table: the maximum table size overflows the system bounds"],
    ]) {
      const result = await post({ action: "shell", raw: command, revision: 1 }, owner);
      assert.deepEqual(result, { revision: 1, passed, output: expected });
      assert.deepEqual(storedDisk(owner), before);
    }
  });

  test("Studio bundled compiler builds and runs memory64 source in the editor and MCP", async () => {
    const owner = "memory64-bundled";
    const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
    const files = {
      "access.watt": readFileSync(fixtures.access.source, "utf8"),
      "mixed.watt": readFileSync(fixtures.mixed.source, "utf8"),
      "invalid-table.watt": "(module (table i64 2 1 funcref))",
      "table64.watt": readFileSync("tests/memory64/table64.wat.txt", "utf8"),
    };
    await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
    let revision = 1;
    // Use the editor's Build and Run requests. The disk has no replacement tools.
    const editor = (current, raw) => post({ action: "shell", raw, current, cwd: "", dirty: false, revision }, owner);
    const table = await editor("table64.watt", "build /home/table64.watt");
    assert.equal(table.passed, true, table.error);
    assert.equal(table.revision, ++revision);
    const wide = await tool("build", { path: "table64.watt" }, owner);
    assert.equal(wide.isError, false);
    assert.equal(wide.structuredContent.wasm, table.download.wasm);
    assert.ok(WebAssembly.validate(Buffer.from(table.download.wasm, "base64")));
    for (const name of ["access", "mixed"]) {
      const path = name + ".watt";
      const bytes = Buffer.from(fixtures[name].hex, "hex");
      const wasm = bytes.toString("base64");
      const built = await editor(path, "build /home/" + path);
      assert.equal(built.passed, true, built.error);
      assert.equal(built.revision, ++revision);
      assert.deepEqual(built.download, { path: "out.wasm", wasm });
      const mcp = await tool("build", { path }, owner);
      assert.equal(mcp.isError, false);
      assert.deepEqual(mcp.structuredContent, { revision, path, bytes: bytes.length, wasm });
    }

    const saved = storedDisk(owner);
    assert.equal(saved.artifacts["out.wasm"], Buffer.from(fixtures.mixed.hex, "hex").toString("base64"));
    const rejected = await editor("invalid-table.watt", "build /home/invalid-table.watt");
    assert.match(rejected.error, /invalid-table\.watt: compiler: .*near byte \d+/);
    assert.equal((await tool("build", { path: "invalid-table.watt" }, owner)).isError, true);
    assert.deepEqual(storedDisk(owner), saved);

    assert.equal(Object.hasOwn(env, key), false);
    try {
      for (const [path, call, limit, expected] of [
        ["access.watt", "main", 65536, "42"],
        ["mixed.watt", "main", 131072, "42"],
        ["access.watt", "far", 65536, /^Error:.*bound/i],
        ["access.watt", "grow 1", 131071, "-1"],
        ["access.watt", "grow 1", 131072, "1"],
        ["mixed.watt", "grow", 196608, "1 -1"],
      ]) {
        env[key] = String(limit);
        const run = await editor(path, "run /home/" + path + " " + call);
        const passed = typeof expected === "string";
        assert.equal(run.revision, revision, run.error);
        assert.equal(run.passed, passed);
        if (passed) assert.equal(run.output, expected);
        else assert.match(run.output, expected);
        const mcp = await tool("run", { path, call }, owner);
        assert.equal(mcp.isError, !passed);
        assert.deepEqual(mcp.structuredContent, { revision, path, passed, output: run.output });
        assert.deepEqual(storedDisk(owner), saved);
      }
    } finally {
      delete env[key];
    }
  });

  test("Studio bundled compiler preserves the previous .wat output after a width error", async () => {
    const owner = "memory64-width";
    const key = "WATT_STUDIO_PROGRAM_MEMORY_BYTES";
    const invalid = readFileSync("tests/memory64/invalid.txt", "utf8")
      .split("\n").find(line => line.startsWith("(module "));
    assert.ok(invalid.includes("(memory i64 1)") && invalid.includes("i32.const 0 i32.load"));
    const files = {
      "access.wat": readFileSync(fixtures.access.source, "utf8"),
      "mixed.wat": readFileSync(fixtures.mixed.source, "utf8"),
      "invalid.wat": invalid,
    };
    await commit(env.DB, owner, { revision: 0, directories: [], files, artifacts: {} });
    let revision = 1;
    const shell = raw => post({ action: "shell", raw, revision }, owner);
    for (const name of ["access", "mixed"]) {
      const path = name + ".wat";
      const result = await shell("build " + path);
      assert.equal(result.passed, true, result.error);
      assert.equal(result.revision, ++revision);
      assert.equal(result.download.wasm, Buffer.from(fixtures[name].hex, "hex").toString("base64"));
      const answer = await tool("run", { path, call: "main" }, owner);
      assert.deepEqual(answer.structuredContent, { revision, path, passed: true, output: "42" });
    }
    const before = storedDisk(owner);
    assert.equal(before.artifacts["out.wasm"], Buffer.from(fixtures.mixed.hex, "hex").toString("base64"));
    const bad = await shell("build invalid.wat");
    assert.deepEqual(Object.keys(bad), ["error"]);
    assert.match(bad.error, /invalid\.wat: compiler:/);
    assert.equal((await tool("build", { path: "invalid.wat" }, owner)).isError, true);
    assert.deepEqual(storedDisk(owner), before);
    assert.equal(Object.hasOwn(env, key), false);
    try {
      for (const [size, output] of [[196608, "1 -1"], [262144, "1 1"]]) {
        env[key] = String(size);
        const saved = await shell("run out.wasm grow");
        assert.equal(saved.passed, true, saved.error);
        assert.equal(saved.output, output);
        const run = await tool("run", { path: "mixed.wat", call: "grow" }, owner);
        assert.deepEqual(run.structuredContent, { revision, path: "mixed.wat", passed: true, output });
        assert.deepEqual(storedDisk(owner), before);
      }
    } finally {
      delete env[key];
    }
  });
}
