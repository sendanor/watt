import { runtimeExports } from "./policy.mjs";
// Only the two bundled modules run directly in the Worker. Targets,
// harnesses and private compilers stay inside fresh Wasmi interpreters.
import { compiler, decode } from "./toolset.mjs";
import { fixedVersion, checkFixed, checkReportSize, declarations, fixedHarness, reserveRows, runFixed } from "./benchmark-v2.mjs";
import { pathOf, loadTools, loadArtifacts, projectSources } from "./disk.mjs";

const utf8 = new TextEncoder();
const hex = n => n.toString(16).padStart(2, "0");
const sha = async bytes =>
  Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), hex).join("");

// Keep the names used for linkage, JSON and pprof intact. In human-readable
// output each observation or diagnostic must occupy just one terminal line.
const controls = /[\x00-\x1f\x7f-\x9f\u2028\u2029]/gu;
const escapes = { "\0": "\\0", "\t": "\\t", "\r": "\\r", "\n": "\\n" };
export function measurementLine(text) {
  return text.replace(controls, c => escapes[c] ?? "\\u{" + c.charCodeAt(0).toString(16) + "}");
}

// Rendering decimal i64 fields separately keeps all their bits when
// the report is consumed by a native tool. Never interpolate user text.
function exact(object) {
  return JSON.stringify(object).replace(/"(checksum|seed|max_ns|old_max_ns|new_max_ns)":"(-?\d+)"/g, '"$1":$2');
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
  if (bytes && (bytes.length !== canonical.length || !bytes.every((b, i) => b === canonical[i])))
    throw Error("Benchmark harness does not match declarations.");
  return canonical;
}

function fixed(cases) {
  return cases.some(entry => entry.signature);
}

function execute(modules, target, harness, iterations, samples, seed, max, retain = false) {
  const vm = runtimeExports(modules.runtime);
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
  let cases = JSON.parse(metadata);
  if (!Array.isArray(cases) || !meter.allowed(cases.length, iterations, samples))
    throw Error("Invalid benchmark work budget.");
  const v2 = fixed(cases);
  if (v2) {
    // Wasm i32 arguments wrap. The host loop must see exactly the counts
    // approved by meter.allowed, even for an untrusted shell request.
    if (iterations !== (iterations >>> 0) || samples !== (samples >>> 0) ||
        BigInt.asUintN(64, seed) !== seed || (max !== null && BigInt.asUintN(64, max) !== max))
      throw Error("Invalid fixed benchmark parameters.");
    cases = declarations(cases);
    const canonical = fixedHarness(cases);
    if (canonical.length !== harness.length || !harness.every((b, i) => b === canonical[i]))
      throw Error("Benchmark harness does not match declarations.");
    if (retain) reserveRows(cases, iterations * samples);
  } else validate(modules, harness, cases);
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
    if (entry.signature) {
      runtime.push(runFixed(vm, meter, entry, iterations, samples, retain, check));
      if (max !== null && !meter.passes(max, 1)) passed = false;
      continue;
    }
    const result = vm.bench_call(entry.input);
    check();
    if (entry.expected !== null && result !== entry.expected)
      throw Error(measurementLine(entry.name) + ": expected " + entry.expected + ", got " + result);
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
    // A mixed report must have replayable samples for the scalar cases too.
    if (!timed && v2) throw Error("Benchmark clock did not advance.");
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

// Preserve the original decimal token for 64-bit fields. If the engine
// lacks JSON source access, reject unsafe integers instead of rounding.
function integer(key, value, context) {
  if (!["seed", "checksum", "max_ns", "old_max_ns", "new_max_ns"].includes(key) || value === null) return value;
  const token = context?.source ?? (Number.isSafeInteger(value) ? String(value) : "");
  if (!/^-?\d+$/.test(token) || token.length > 20) throw Error("Invalid benchmark integer.");
  const number = BigInt(token);
  const clipped = key === "checksum" ? BigInt.asIntN(64, number) : BigInt.asUintN(64, number);
  if (number !== clipped) throw Error("Benchmark integer out of range.");
  return String(number);
}

function evaluate(meter, report, max) {
  let passed = true;
  const { workload, runtime } = report;
  for (const [i, row] of runtime.entries()) {
    const entry = workload.cases[i];
    const { name, expected } = entry;
    if (entry.signature) checkFixed(entry, row, workload.iterations * workload.samples);
    else if (row.result !== (row.result | 0) || (expected !== null && row.result !== expected) ||
        (report.format === fixedVersion && Object.hasOwn(row, "results"))) throw Error("Invalid baseline samples.");
    if (row.name !== name ||
        typeof row.checksum !== "string" || !Array.isArray(row.samples_ns_per_op) ||
        row.samples_ns_per_op.length !== workload.samples || !row.samples_ns_per_op.every(Number.isFinite))
      throw Error("Invalid baseline samples.");
    meter.reset();
    for (const ns of row.samples_ns_per_op) meter.record(ns);
    if (!meter.passes(0n, 0) || !Number.isFinite(meter.median()) || !Number.isFinite(meter.rate()))
      throw Error("Invalid baseline statistics.");
    row.median_ns_per_op = meter.median();
    row.mad_ns_per_op = meter.mad();
    row.ops_per_second = meter.rate();
    if (max !== null && !meter.passes(BigInt(max), 1)) passed = false;
  }
  report.max_ns = max;
  report.passed = passed;
}

async function saved(modules, meter, encoded) {
  // A native report may carry u64 host measurements above the exact Number
  // range. Preserve the decimal tokens on v2 recheck without changing v1.
  const wide = [];
  const text = new TextDecoder("utf-8", { fatal: true }).decode(decode(encoded));
  const report = JSON.parse(text, function (key, value, context) {
    if (typeof value === "number" && !Number.isSafeInteger(value) &&
        ["setup_fuel", "fuel_per_case", "source_build_ns", "cold_compile_ns", "instantiate_ns"].includes(key))
      wide.push([this, key, context?.source]);
    return integer(key, value, context);
  });
  if (report.format === fixedVersion) {
    for (const [object, key, token] of wide) {
      if (object !== report.build && object !== report.environment) continue;
      if (!token || !/^\d{1,20}$/.test(token) || BigInt(token) > 0xffffffffffffffffn || !JSON.rawJSON)
        throw Error("Invalid benchmark integer.");
      object[key] = JSON.rawJSON(token);
    }
  }
  const { cases, iterations, samples, seed } = report.workload;
  if (!Array.isArray(cases) || !Array.isArray(report.runtime) || report.runtime.length !== cases.length ||
      iterations !== (iterations >>> 0) || samples !== (samples >>> 0) || typeof seed !== "string" ||
      !meter.allowed(cases.length, iterations, samples) || !/^[a-f0-9]{64}$/.test(report.target_sha256) ||
      !Array.isArray(report.unavailable) || !report.build || !report.environment ||
      !(report.max_ns === null || typeof report.max_ns === "string")) throw Error("Invalid baseline workload.");
  // Canonical field order matches serde even when a JSON editor reordered keys.
  const v2 = fixed(cases);
  if (v2 !== (report.format === fixedVersion)) throw Error("Invalid baseline format.");
  report.workload = { cases: v2 ? declarations(cases) : cases.map(({ target, name, input, expected, range }) =>
    ({ target, name, input, expected, range })), iterations, samples, seed };
  if (v2) reserveRows(report.workload.cases, iterations * samples);
  const harness = v2 ? fixedHarness(report.workload.cases) : validate(modules, null, report.workload.cases);
  if (await sha(harness) !== report.harness_sha256 || await sha(utf8.encode(exact(report.workload))) !== report.workload_sha256)
    throw Error("Invalid baseline digest.");
  report.changes = [];
  report.comparisons = [];
  evaluate(meter, report, report.max_ns);
  return { report, harness };
}

function threshold(report, old) {
  if (report.max_ns !== old.max_ns) report.changes.push({
    kind: "THRESHOLD_CHANGED", old_max_ns: old.max_ns, new_max_ns: report.max_ns,
    old_passed: old.passed, new_passed: report.passed,
  });
}

// Wasmi does not identify the physical CPU. Even two successful cross-runs
// cannot establish a speedup. Keep execution failures distinct from that case.
function cross(modules, meter, workload, harness, before, candidate) {
  const { iterations, samples, seed } = workload.workload;
  function run(bytes) {
    try {
      execute(modules, bytes, harness, iterations, samples, BigInt(seed), null);
      return null;
    } catch (error) {
      return error.message;
    }
  }
  const baseline_error = run(before);
  const candidate_error = candidate ? run(candidate) : null;
  if (baseline_error || candidate_error) return {
    workload_sha256: workload.workload_sha256, status: "incomparable",
    reason: "CROSS_RUN_FAILED", baseline_error, candidate_error,
  };
  return unmatched(meter.comparison(0, 0, 0));
}

function unmatched(plan) {
  return { status: "incomparable", reason: plan === 0 ? "WORKLOAD_CHANGED" : "ENVIRONMENT_CHANGED_OR_UNKNOWN" };
}

async function compare(modules, meter, saved, report, target, harness, before) {
  const old = saved.report;
  threshold(report, old);
  if (old.target_sha256 !== report.target_sha256) report.changes.push({
    kind: "IMPLEMENTATION_CHANGED", old: old.target_sha256, new: report.target_sha256,
  });
  const changed = old.workload_sha256 !== report.workload_sha256;
  if (changed) report.changes.push({
    kind: "WORKLOAD_CHANGED", old: old.workload, new: report.workload,
    old_sha256: old.workload_sha256, new_sha256: report.workload_sha256,
  });
  const plan = meter.comparison(+changed, +!!before, 0);
  if (!before) {
    report.comparisons.push(unmatched(plan));
    return;
  }
  if (await sha(before) !== old.target_sha256) throw Error("Baseline target digest mismatch.");
  if (plan === 4) report.comparisons.push(cross(modules, meter, old, saved.harness, before, target));
  report.comparisons.push(cross(modules, meter, report, harness, before, null));
}

function finish(report, path, format) {
  const { runtime, passed, max_ns: limit, workload: { iterations, samples } } = report;
  const lines = runtime.map(t => measurementLine(t.name) + " result=" +
    (Array.isArray(t.result) ? "[" + t.result.join(", ") + "]" : t.result) + " iterations=" + iterations + " samples=" + samples +
    (t.median_ns_per_op === null ? " timing unavailable" :
      " median=" + t.median_ns_per_op.toFixed(2) + " ns/op MAD=" + t.mad_ns_per_op.toFixed(2) +
      " throughput=" + t.ops_per_second.toFixed(0) + " ops/s"));
  // Comparison rows are themselves JSON. Use four-digit JSON escapes.
  for (const row of [...report.changes, ...report.comparisons])
    lines.push(exact(row).replace(controls, c => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0")));
  lines.push((passed ? "PASS" : "FAIL") + (limit ? " max_ns=" + limit : ""));
  const json = exact(report);
  if (report.format === fixedVersion && (path || format === "json")) checkReportSize(json);
  return { path, json, passed, output: format === "json" ? json : lines.join("\n") };
}

export async function benchmark(modules, disk, args, resolve, binary) {
  const [, program, source, impl, suite, count, repeats, initial, limit, format, report,
    baseline, previous, recheck, root] = args;
  const path = report ? pathOf(resolve(report), true) : "";
  const folder = root ? resolve(root) : "";
  if (folder && !disk.directories.includes(folder)) throw Error("Directory not found.");
  const meter = new WebAssembly.Instance(modules.measure, {}).exports;
  const max = limit ? BigInt(limit) : null;
  async function read(name) {
    const file = pathOf(resolve(name), true);
    if (path === file || !file.endsWith(".json") || !Object.hasOwn(disk.artifacts, file))
      throw Error("Choose an existing JSON report and a separate output.");
    await loadArtifacts(disk, [file]);
    return saved(modules, meter, disk.artifacts[file]);
  }
  if (recheck) {
    const { report: result } = await read(recheck);
    // The new threshold came from the shell, outside saved()'s checked
    // JSON integers. Reject it before the driver's i64 argument wraps.
    if (result.format === fixedVersion && (max === null || BigInt.asUintN(64, max) !== max))
      throw Error("Invalid fixed benchmark parameters.");
    const old = { max_ns: result.max_ns, passed: result.passed };
    evaluate(meter, result, max.toString());
    threshold(result, old);
    return finish(result, path, format);
  }
  const old = baseline ? await read(baseline) : null;
  const inputs = [source, impl, suite, previous].filter(Boolean).map(resolve);
  const binaries = inputs.filter(name => name.endsWith(".wasm"));
  if (program) binaries.push(resolve(program));
  await loadArtifacts(disk, binaries);
  const override = program ? binary(resolve(program)) : undefined;
  const snapshot = disk.toolset?.bench ? disk.toolset : null;
  const roots = inputs.filter(name => !name.endsWith(".wasm"));
  if (roots.length && snapshot && !program) await loadTools(disk, ["compiler"]);
  const files = await projectSources(disk, modules, roots, folder);
  function artifact(input, bench) {
    const name = resolve(input);
    if (name.endsWith(".wasm") && !(bench && suite)) return binary(name);
    if (!name.endsWith(".wasm")) pathOf(name);
    const cmd = ["compiler.wasm", ...(bench ? ["bench", "--emit-wasm"] : ["build"]), name, "-o", "work.wasm"];
    if (bench && suite) cmd.push("--suite", pathOf(resolve(suite)));
    return compiler(modules, snapshot, cmd, files, ["work.wasm"], override).writes.get("work.wasm");
  }
  const harness = artifact(source, true);
  if (format === "emit") {
    if (!path.endsWith(".wasm") || path === resolve(source) || (program && path === resolve(program)) ||
        (source.endsWith(".wasm") && !suite)) throw Error("Invalid benchmark output.");
    return { path, bytes: harness, passed: true, output: "" };
  }
  const target = artifact(impl || source, false);
  const iterations = Number(count), samples = Number(repeats);
  const seed = BigInt(initial);
  // The saved baseline is verified independently. Text comparisons need
  // only the workload and summary from the new run, even for cross-runs.
  const retain = Boolean(path || format === "json");
  const { cases, runtime, clock, passed } = execute(modules, target, harness, iterations, samples, seed, max, retain);
  const workload = { cases, iterations, samples, seed: seed.toString() };
  const unavailable = ["allocations_per_op", "allocated_bytes_per_op", "source_build_ns", "cold_compile_ns", "instantiate_ns"];
  if (!clock) unavailable.push("timing");
  const result = {
    target_sha256: await sha(target), harness_sha256: await sha(harness),
    workload_sha256: await sha(utf8.encode(exact(workload))),
    environment: { runtime: "wasmi-0.46.0", engine: "interpreter", driver: "watt.measure.v1",
      fuel: true, generator: "lcg64-v1", warmup_calls: 32, cpu: null },
    workload, max_ns: max === null ? null : max.toString(),
    build: { wasm_bytes: target.length, source_build_ns: null, cold_compile_ns: null, instantiate_ns: null },
    runtime, unavailable, passed, changes: [], comparisons: [],
  };
  if (fixed(cases)) {
    result.format = fixedVersion;
    result.environment.generator = cases.some(c => !c.signature) ? "lcg64-v1+fixed-v2" : "fixed-v2";
  }
  if (old) await compare(modules, meter, old, result, target, harness, previous && artifact(previous, false));
  return finish(result, path, format);
}
