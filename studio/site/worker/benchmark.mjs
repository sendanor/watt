// Only the two bundled modules run directly in the Worker. Targets,
// harnesses and private compilers stay inside fresh Wasmi interpreters.
import { compiler } from "./toolset.mjs";
import { pathOf } from "./disk.mjs";

const utf8 = new TextEncoder();
const hex = n => n.toString(16).padStart(2, "0");
const sha = async bytes =>
  Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), hex).join("");

// Rendering decimal i64 fields separately keeps all their bits when
// the report is consumed by a native tool. Never interpolate user text.
function exact(object) {
  return JSON.stringify(object).replace(/"(checksum|seed|max_ns)":"(-?\d+)"/g, '"$1":$2');
}

// Only a canonical harness may call the target. Rebuild the declaration
// with the trusted compiler and no disk. Encode every name byte as a WAT
// escape so untrusted metadata cannot supply code or additional imports.
function validate(modules, bytes, cases) {
  const quote = text => '"' + Array.from(utf8.encode(text), b => "\\" + hex(b)).join("") + '"';
  const names = new Set();
  const specs = [];
  for (const { target, name, input, expected, range } of cases) {
    if (typeof target !== "string" || typeof name !== "string" || !Array.isArray(range) ||
        range.length !== 2 || ![input, ...range, ...(expected === null ? [] : [expected])].every(Number.isInteger))
      throw Error("Invalid benchmark metadata.");
    const id = "$" + quote(target);
    names.add(id);
    const check = expected === null ? "" : "(expect " + expected + ")";
    specs.push("(benchmark " + id + " " + quote(name) + " (args " + input + ")" +
      check + "(range " + range.join(" ") + "))");
  }
  const members = Array.from(names, id => "(func " + id + " (param i32) (result i32))");
  const source = "(interface $I " + members.join("") + ")(benchmark-suite $B (target $I)" + specs.join("") + ")";
  const args = ["compiler.wasm", "bench", "--emit-wasm", "suite.watt", "-o", "check.wasm"];
  const canonical = compiler(modules, null, args, { "suite.watt": source }, ["check.wasm"]).writes.get("check.wasm");
  if (bytes.length !== canonical.length || !bytes.every((b, i) => b === canonical[i]))
    throw Error("Benchmark harness does not match declarations.");
}

function execute(modules, target, harness, iterations, samples, seed, max) {
  const vm = new WebAssembly.Instance(modules.runtime, {}).exports;
  const meter = new WebAssembly.Instance(modules.measure, {}).exports;
  const size = target.length + harness.length;
  if (size > 1048576) throw Error("Benchmark modules exceed 1 MiB.");
  const start = vm.prepare(size);
  const bytes = new Uint8Array(vm.memory.buffer, start, size);
  bytes.set(target);
  bytes.set(harness, target.length);
  const message = n => new TextDecoder().decode(new Uint8Array(vm.memory.buffer, vm.output(), n));
  const metadata = message(vm.bench_open(target.length));
  if (metadata.startsWith("Error:")) throw Error(metadata);
  const cases = JSON.parse(metadata);
  if (!Array.isArray(cases) || !meter.allowed(cases.length, iterations, samples))
    throw Error("Invalid benchmark work budget.");
  validate(modules, harness, cases);
  meter.workload.set(0, vm.bench_call);
  const check = () => {
    const n = vm.bench_error();
    if (n) throw Error(message(n));
  };
  const runtime = [];
  let passed = true;
  let clock = true;
  for (const [i, entry] of cases.entries()) {
    if (!vm.bench_select(i)) throw Error("Missing benchmark export.");
    const result = vm.bench_call(entry.input);
    check();
    if (entry.expected !== null && result !== entry.expected)
      throw Error(entry.name + ": expected " + entry.expected + ", got " + result);
    meter.prepare(iterations, seed, ...entry.range);
    check();
    let checksum;
    const times = [];
    for (let j = 0; j < samples; j++) {
      const before = performance.now();
      checksum = meter.sample();
      const elapsed = Math.round((performance.now() - before) * 1e6);
      check();
      times.push(meter.observe(BigInt(Math.max(0, elapsed))));
    }
    const timed = meter.passes(0n, 0);
    if (!timed) clock = false;
    if (max !== null && !meter.passes(max, 1)) passed = false;
    runtime.push({
      name: entry.name, result, checksum: checksum.toString(),
      samples_ns_per_op: timed ? times : [],
      median_ns_per_op: timed ? meter.median() : null,
      mad_ns_per_op: timed ? meter.mad() : null,
      ops_per_second: timed ? meter.rate() : null,
    });
  }
  return { cases, runtime, clock, passed };
}

export async function benchmark(modules, disk, args, resolve, binary) {
  const [, program, source, impl, suite, count, repeats, initial, limit, format, report] = args;
  const path = report ? pathOf(resolve(report), true) : "";
  const override = program ? binary(resolve(program)) : undefined;
  const snapshot = disk.toolset?.bench ? disk.toolset : null;
  function artifact(input, bench) {
    const name = resolve(input);
    if (name.endsWith(".wasm") && !(bench && suite)) return binary(name);
    if (!name.endsWith(".wasm")) pathOf(name);
    const cmd = ["compiler.wasm", ...(bench ? ["bench", "--emit-wasm"] : ["build"]), name, "-o", "work.wasm"];
    if (bench && suite) cmd.push("--suite", pathOf(resolve(suite)));
    return compiler(modules, snapshot, cmd, disk.files, ["work.wasm"], override).writes.get("work.wasm");
  }
  const harness = artifact(source, true);
  const target = artifact(impl || source, false);
  const iterations = Number(count), samples = Number(repeats);
  const seed = BigInt(initial), max = limit ? BigInt(limit) : null;
  const { cases, runtime, clock, passed } = execute(modules, target, harness, iterations, samples, seed, max);
  const workload = { cases, iterations, samples, seed: seed.toString() };
  const unavailable = ["allocations_per_op", "allocated_bytes_per_op", "source_build_ns", "cold_compile_ns", "instantiate_ns"];
  if (!clock) unavailable.push("timing");
  const json = exact({
    target_sha256: await sha(target), harness_sha256: await sha(harness),
    workload_sha256: await sha(utf8.encode(exact(workload))),
    environment: { runtime: "wasmi-0.46.0", engine: "interpreter", driver: "watt.measure.v1",
      fuel: true, generator: "lcg64-v1", warmup_calls: 32, cpu: null },
    workload, max_ns: max === null ? null : max.toString(),
    build: { wasm_bytes: target.length, source_build_ns: null, cold_compile_ns: null, instantiate_ns: null },
    runtime, unavailable, passed, changes: [], comparisons: [],
  });
  const lines = runtime.map(t => t.name + " result=" + t.result + " iterations=" + count + " samples=" + repeats +
    (t.median_ns_per_op === null ? " timing unavailable" :
      " median=" + t.median_ns_per_op.toFixed(2) + " ns/op MAD=" + t.mad_ns_per_op.toFixed(2) +
      " throughput=" + t.ops_per_second.toFixed(0) + " ops/s"));
  lines.push((passed ? "PASS" : "FAIL") + (limit ? " max_ns=" + limit : ""));
  return { path, json, passed, output: format === "json" ? json : lines.join("\n") };
}
