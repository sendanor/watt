// Run from the repository root with Node 24 after staging Studio.
// Each sample uses a fresh process. Exclude startup and compilation of the
// trusted compiler module. Keep creation of each WASI instance in the timing.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync as read } from "node:fs";
import { build } from "./site/worker/toolset.mjs";
import { compile } from "./site/worker/wasm.mjs";

const [dir = "target/sites/watt-studio", name, mode] = process.argv.slice(2);
if (name) {
  const compiler = new WebAssembly.Module(read(dir + "/worker/compiler.wasm"));
  const file = "main.watt";
  const files = { [file]: read("examples/" + name + ".watt", "utf8") };
  const split = () => ({
    binary: compile(compiler, files, file),
    suite: compile(compiler, files, file, true),
  });
  const paired = () => build({ compiler }, null, files, file, true);
  const run = mode === "paired" ? paired : split;
  const start = performance.now();
  const first = run();
  const single = performance.now() - start;
  for (let i = 0; i < 6; i++) run();
  let last;
  const warm = performance.now();
  for (let i = 0; i < 16; i++) last = run();
  const batch = (performance.now() - warm) / 16;
  const reference = mode === "paired" ? split() : paired();
  assert.deepEqual(first, reference);
  assert.deepEqual(last, reference);
  console.log(JSON.stringify({ single, batch }));
} else {
  const median = (data) => data.sort((a, b) => a - b)[Math.floor(data.length / 2)];
  console.log("source,mode,sample,first_ms,batch_ms_per_build");
  for (const fixture of ["square/square", "types/records", "compat/report"]) {
    const samples = { separate: [], paired: [] };
    const order = Object.keys(samples);
    for (let i = 1; i <= 15; i++) {
      for (const variant of order) {
        const sample = JSON.parse(execFileSync(process.execPath, [process.argv[1], dir, fixture, variant]));
        samples[variant].push(sample);
        console.log([fixture, variant, i, sample.single, sample.batch].join(","));
      }
      order.reverse();
    }
    for (const key of ["single", "batch"]) {
      const ms = Object.values(samples).map((rows) => median(rows.map((s) => s[key])));
      console.error(fixture, key, "separate / paired (ms)", ...ms.map((n) => n.toFixed(3)));
    }
  }
}
