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

// Instantiate only the bundled driver and interpreter in the Worker.
// The interpreter validates and executes both binaries without capabilities.
export function collectCounters(modules, binary, name, iterations) {
  const vm = new WebAssembly.Instance(modules.runtime, {}).exports;
  const label = new TextEncoder().encode(name);
  function run(code, prefix) {
    const size = code.length + label.length;
    if (size > 1048576) throw Error("Profile input exceeds 1 MiB.");
    const start = vm.prepare(size);
    const input = new Uint8Array(vm.memory.buffer, start, size);
    input.set(code);
    input.set(label, code.length);
    let length = vm.profile(code.length, iterations, prefix);
    let elapsed = null;
    if (!length) {
      const before = performance.now();
      length = vm.profile_run();
      const ns = Math.round((performance.now() - before) * 1e6);
      if (Number.isSafeInteger(ns) && ns > 0) elapsed = ns;
      if (!length) length = vm.profile_finish();
    }
    const result = JSON.parse(new TextDecoder().decode(new Uint8Array(vm.memory.buffer, vm.output(), length)));
    if (result.error) throw Error(result.error);
    return { ...result, elapsed };
  }
  const { results, elapsed: plain_ns } = run(binary, 0);
  const meter = new WebAssembly.Instance(modules.measure).exports;
  const bytes = new Uint8Array(meter.memory.buffer);
  bytes.set(binary);
  const size = meter.instrument(binary.length);
  const view = new DataView(bytes.buffer);
  const word = at => view.getUint32(at, true);
  const instrumented = bytes.subarray(2097152, 2097152 + size);
  const measured = run(instrumented, word(4001204));
  if (results.some((n, i) => measured.results[i] !== n)) throw Error("Instrumented results differ.");
  const sites = Array.from({ length: word(4001200) }, (_, i) => {
    const at = 1048576 + 16 * i;
    const offset = word(at + 4);
    return { function: word(at), name: `wasm-function[${word(at)}]`, exclusive: 0, inclusive: 0,
      offset, hits: measured.counters["hits_" + offset],
      growth_pages: word(at + 12) ? measured.counters["pages_" + offset] : null };
  });
  const instrumented_ns = measured.elapsed;
  const instrumented_ratio = plain_ns && instrumented_ns ? instrumented_ns / plain_ns : null;
  return { results, sites, instrumented, timing: { plain_ns, instrumented_ns, instrumented_ratio,
    sampled_ns: null, sampled_ratio: null } };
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
