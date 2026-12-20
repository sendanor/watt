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
    if (!functions.has(site.function)) functions.set(site.function, site);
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
