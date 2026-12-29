import { runtimeExports } from "./policy.mjs";
// Only the trusted WATT decoder reads compiler metadata. File labels
// never authorize reads, including when a private compiler supplied them.
export function readLocations(measure, mapped) {
  const meter = new WebAssembly.Instance(measure).exports;
  const bytes = new Uint8Array(meter.memory.buffer, 0, 2097152);
  bytes.set(mapped);
  const end = meter.locations(mapped.length);
  const view = new DataView(bytes.buffer);
  const word = at => view.getUint32(at, true);
  const utf8 = new TextDecoder("utf-8", { fatal: true });
  const locations = new Map();
  for (let i = 0; i < word(4001200); i++) {
    const at = 2097152 + i * 16;
    const label = word(at + 4);
    const file = utf8.decode(bytes.subarray(label + 4, label + 4 + word(label)));
    locations.set(word(at), { file, line: word(at + 8), column: word(at + 12) });
  }
  return { bytes: mapped.subarray(0, end), locations };
}

// Only the interpreter resolves the export and parses WAT. Keep its
// integer, float and vector bits as fixed-width strings in all three passes.
const digits = new Map([["i32", 8], ["i64", 16], ["f32", 8], ["f64", 16], ["v128", 32]]);
function tuple(types, values) {
  return Array.isArray(values) && values.length === types.length && values.every((value, i) =>
    typeof value === "string" && value.length === 2 + digits.get(types[i]) && /^0x[0-9a-f]+$/.test(value));
}

function profileValues({ format, signature, args, results }, iterations, arity) {
  if (!Array.isArray(results) || results.length !== iterations) throw Error("Invalid profile result count.");
  if (format === undefined) {
    if (arity || signature !== undefined || args !== undefined || !results.every(n => n === (n | 0)))
      throw Error("Invalid scalar profile results.");
    return { results };
  }
  const { params, results: types } = signature ?? {};
  if (format !== "watt.profile.v2" || !Array.isArray(params) || !Array.isArray(types) ||
      params.length !== arity || !tuple(params, args) || !results.every(row => tuple(types, row)) ||
      (!arity && types.length === 1 && types[0] === "i32"))
    throw Error("Invalid numeric profile results.");
  return { format, signature: { params, results: types }, args, results };
}

// Compare the checked tuples without serializing an entire series again.
// Both result arrays already have exactly one row per requested iteration.
function sameValues(a, b) {
  const same = (left, right) => left.length === right.length && left.every((value, i) => value === right[i]);
  if (a.format !== b.format) return false;
  if (!a.format) return same(a.results, b.results);
  return same(a.signature.params, b.signature.params) && same(a.signature.results, b.signature.results) &&
    same(a.args, b.args) && a.results.every((row, i) => same(row, b.results[i]));
}

// The driver uses i32 status codes. Studio can only run cooperative
// sampling; a Wasmtime epoch pass is never available to this host.
const cooperativeCapability = 2;
const plainPass = 1;
const countedPass = 2;
const cooperativePass = 4;
const ready = 5;
const sampleLimit = 4096;

function requirePass(next, expected) {
  if (next !== expected) throw Error("Profile driver rejected the pass sequence.");
}

// Instantiate only the bundled driver and interpreter in the Worker.
// The interpreter validates and executes both binaries without capabilities.
export function collectCounters(modules, binary, name, iterations, requested = false, literals = []) {
  const vm = runtimeExports(modules.runtime);
  const utf8 = new TextEncoder();
  const label = utf8.encode(name);
  // Append a UTF-8 JSON array with one string per argv entry. A quoted
  // v128.const stays one string. Empty calls keep the original ABI.
  const operands = literals.length ? utf8.encode(JSON.stringify(literals)) : null;
  const stacks = [];
  let meter, instrumented;
  function run(code, prefix, sampler) {
    const size = code.length + label.length + (operands?.length ?? 0);
    if (size > 1048576) throw Error("Profile input exceeds 1 MiB.");
    if (operands && typeof vm.profile2 !== "function") throw Error("Profile runtime does not support --arg.");
    const start = vm.prepare(size);
    const input = new Uint8Array(vm.memory.buffer, start, size);
    input.set(code);
    input.set(label, code.length);
    if (operands) input.set(operands, code.length + label.length);
    let length = operands
      ? vm.profile2(code.length, iterations, prefix, label.length)
      : vm.profile(code.length, iterations, prefix);
    let elapsed = null;
    if (!length) {
      // Wasmi has validated the original module and prepared its export.
      // Check known metadata before the first call, outside the timer.
      if (meter === undefined) {
        meter = new WebAssembly.Instance(modules.measure).exports;
        const bytes = new Uint8Array(meter.memory.buffer);
        bytes.set(binary);
        try {
          const count = meter.instrument(binary.length);
          instrumented = bytes.subarray(2097152, 2097152 + count);
        } catch (error) {
          const offset = new DataView(bytes.buffer).getUint32(4001212, true);
          if (offset) throw Error(`Invalid metadata.code.branch_hint payload at byte ${offset}.`);
          throw error;
        }
        // Keep the pass state in this one driver instance. No request or
        // result data enters its linear memory to advance the protocol.
        const first = meter.profile_begin(Number(requested), cooperativeCapability, iterations, requested ? sampleLimit : 0);
        if (first !== plainPass) throw Error("Profile driver rejected the request.");
      }
      const before = performance.now();
      let next = before + 0.2;
      do {
        length = vm.profile_run();
        if (sampler && length === -1) {
          // Wasmi pauses before the last operation in each full batch.
          // Never fabricate missed samples or count a return as a leaf.
          const now = performance.now();
          const events = new Int32Array(vm.memory.buffer, vm.trace_events(), vm.trace_length());
          for (let i = 0; i < events.length; ++i) {
            const due = i === events.length - 1 && now >= next && stacks.length < sampleLimit;
            const depth = sampler.capture(events[i], Number(due));
            if (depth) {
              stacks.push(Array.from(new Uint32Array(sampler.memory.buffer, 0, depth)));
              next = now + 0.2;
            }
          }
        }
      } while (length === -1);
      const ns = Math.round((performance.now() - before) * 1e6);
      if (Number.isSafeInteger(ns) && ns > 0) elapsed = ns;
      if (!length) length = vm.profile_finish();
    }
    const result = JSON.parse(new TextDecoder().decode(new Uint8Array(vm.memory.buffer, vm.output(), length)));
    if (result.error) throw Error(result.error);
    return { values: profileValues(result, iterations, literals.length), counters: result.counters, elapsed };
  }
  const { values, elapsed: plain_ns } = run(binary, 0);
  requirePass(meter.profile_step(plainPass, values.results.length, 1, 0, 0), countedPass);
  const view = new DataView(meter.memory.buffer);
  const word = at => view.getUint32(at, true);
  const measured = run(instrumented, word(4001204));
  const matched = sameValues(values, measured.values);
  const siteCount = word(4001200);
  const next = meter.profile_step(countedPass, measured.values.results.length, Number(matched), siteCount, 0);
  if (!matched) throw Error("Instrumented results differ.");
  requirePass(next, requested ? cooperativePass : ready);
  const sites = Array.from({ length: siteCount }, (_, i) => {
    const at = 1048576 + 16 * i;
    const offset = word(at + 4);
    return { function: word(at), name: `wasm-function[${word(at)}]`, exclusive: 0, inclusive: 0,
      offset, hits: measured.counters["hits_" + offset],
      growth_pages: word(at + 12) ? measured.counters["pages_" + offset] : null };
  });
  const instrumented_ns = measured.elapsed;
  const instrumented_ratio = plain_ns && instrumented_ns ? instrumented_ns / plain_ns : null;
  const cpu = { requested, enabled: false, period_us: 200, stacks, samples: 0,
    unattributed: 0, sample_limit_reached: false };
  const timing = { plain_ns, instrumented_ns, instrumented_ratio, sampled_ns: null, sampled_ratio: null };
  const report = { ...values, sites, instrumented, timing, cpu };
  if (next === ready) return report;
  // Trace rewriting shares the instrumenter's output offsets. A separate
  // instance keeps the counted binary and its metadata intact.
  const sampler = new WebAssembly.Instance(modules.measure).exports;
  const memory = new Uint8Array(sampler.memory.buffer);
  memory.set(binary);
  const length = sampler.trace(binary.length);
  // Report the trace rewriter's count independently from the counted copy.
  const sampledSites = new DataView(memory.buffer).getUint32(4001200, true);
  const sampled = run(memory.subarray(2097152, 2097152 + length), 2, sampler);
  const sampledMatch = sameValues(values, sampled.values);
  const completed = meter.profile_step(cooperativePass, sampled.values.results.length, Number(sampledMatch), sampledSites, stacks.length);
  if (!sampledMatch) throw Error("Sampled results differ.");
  requirePass(completed, ready);
  cpu.enabled = true;
  cpu.samples = stacks.length;
  cpu.sample_limit_reached = stacks.length === sampleLimit;
  timing.sampled_ns = sampled.elapsed;
  timing.sampled_ratio = plain_ns && sampled.elapsed ? sampled.elapsed / plain_ns : null;
  const words = new Uint32Array(memory.buffer);
  let end = 0;
  for (const stack of stacks) {
    words[end++] = stack.length;
    words.set(stack, end);
    end += stack.length;
  }
  cpu.unattributed = sampler.attribute(end * 4, sites.length, stacks.length);
  sites.forEach((site, i) => {
    site.exclusive = words[524288 + 3 * i];
    site.inclusive = words[524289 + 3 * i];
  });
  return report;
}

// Copy each row before the next WATT call overwrites the output arena.
export function profileDetails(measure, sites, cpu, timing, text) {
  const meter = new WebAssembly.Instance(measure).exports;
  const bytes = new Uint8Array(meter.memory.buffer);
  const utf8 = new TextDecoder("utf-8", { fatal: true });
  const read = size => utf8.decode(bytes.subarray(2097152, 2097152 + size));
  const labels = read(meter.limitations(cpu.samples, Number(sites.every(s => s.line)),
    Number(timing.instrumented_ratio !== null)));
  const rows = [];
  if (text) {
    const encoder = new TextEncoder();
    for (const site of sites) {
      const file = encoder.encode(site.file);
      bytes.set(file);
      rows.push(read(meter.site(file.length, site.line, site.column, site.function, site.offset,
        BigInt(site.hits), site.exclusive, site.inclusive, BigInt(site.growth_pages ?? -1))));
    }
    rows.push("unavailable: " + labels);
  }
  return { unavailable: labels.split(", "), rows };
}

// Adapt trusted runtime observations to the WATT measurement ABI. Use a
// separate instance so serialization cannot affect a running measurement.
export function encodeProfile(measure, report) {
  const meter = new WebAssembly.Instance(measure).exports;
  const bytes = new Uint8Array(meter.memory.buffer, 0, 2097152);
  const view = new DataView(bytes.buffer, 0, bytes.length);
  const utf8 = new TextEncoder();
  let end = 0;
  function word(value) {
    if (value !== (value >>> 0)) throw Error("Invalid profile index.");
    view.setUint32(end, value, true);
    end += 4;
  }
  function count(value, max) {
    if (typeof value !== "bigint" && !Number.isSafeInteger(value)) throw Error("Imprecise profile count.");
    const n = BigInt(value);
    if (n < 0n || n > max) throw Error("Profile count out of range.");
    view.setBigUint64(end, n, true);
    end += 8;
  }
  function label(text) {
    const data = utf8.encode(text);
    word(data.length);
    bytes.set(data, end);
    end += data.length;
  }
  const { sites, cpu: { stacks } } = report;
  const functions = new Map();
  for (const site of sites) {
    if (site.function > 0xfffffffd) throw Error("Invalid function index.");
    word(site.function);
    word(site.offset);
    word(site.line);
    word(site.column);
    count(site.hits, 0x7fffffffffffffffn);
    count(site.growth_pages ?? 0, 0x7fffffffffffn);
    if (!functions.has(site.function) || site.line) functions.set(site.function, site);
  }
  const ids = [...functions.keys()].sort((a, b) => a - b);
  for (const id of ids) word(id);
  for (const stack of stacks) {
    word(stack.length);
    for (const frame of stack) {
      if (frame !== null && frame >= sites.length) throw Error("Invalid profile frame.");
      word(frame ?? 0xffffffff);
    }
  }
  label("Wasm SHA-256 " + report.wasm_sha256);
  label("Unavailable measurements: " + report.unavailable.join(", "));
  for (const id of ids) {
    const site = functions.get(id);
    label(site.name);
    label(site.file);
  }
  const size = meter.pprof(end, sites.length, ids.length, stacks.length);
  return new Uint8Array(meter.memory.buffer, bytes.length, size).slice();
}
