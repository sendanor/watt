// Only the trusted shell plan selects files. A profile may change its
// report, but cannot add an import, open another disk or publish artifacts.
import { directory } from "./paths.mjs";
import { pathOf, loadSources, loadTools, projectSources } from "./disk.mjs";
import { compiler, encode, tool } from "./toolset.mjs";
import { productValidator } from "./wasm.mjs";
import { hex } from "./access.mjs";

const utf8 = new TextEncoder();
const string = value => typeof value === "string" && !/[\ud800-\udfff]/u.test(value);
const strings = row => Array.isArray(row) && row.every(string);
function fields(value, expected) {
  const keys = Object.keys(value);
  return keys.length === expected.length && keys.every((key, i) => key === expected[i]);
}

// source.watt writes every ASCII control as lowercase \u00xx. Consume
// escaped backslashes in pairs so literal WAT escapes survive unchanged.
const controls = { b: "0008", t: "0009", n: "000a", f: "000c", r: "000d" };
const guestJSON = value => JSON.stringify(value).replace(/\\[\\btnfr]/g,
  pair => pair[1] === "\\" ? pair : "\\u" + controls[pair[1]]);

function validReport({ symbols, tasks, rules }, file, length) {
  const span = s => fields(s, ["line", "column", "start", "end"]) &&
    Object.values(s).every(Number.isSafeInteger) && s.line > 0 && s.column > 0 &&
    s.start >= 0 && s.start <= s.end && s.end <= length;
  const field = f => fields(f, ["id", "kind", "value", "span", "ty"]) &&
    strings([f.id, f.value, f.ty]) && ["doc", "test", "code"].includes(f.kind) && span(f.span);
  const symbol = s => fields(s, ["name", "exports", "span", "params", "results", "fields"]) &&
    string(s.name) && strings(s.exports) && span(s.span) &&
    s.params.every(pair => strings(pair) && pair.length === 2) && strings(s.results) && s.fields.every(field);
  const task = t => Array.isArray(t) && t.length === 4 && ["TODO", "FIXME"].includes(t[0]) &&
    string(t[1]) && span(t[2]) && t[3] === file;
  // Dependencies describe source imports. Only the existing selected
  // compiler view resolves them, never this transport.
  const rule = r => Array.isArray(r) && (r.length === 2 && strings(r) ||
    r.length === 3 && Number.isSafeInteger(r[0]) && r[0] > 0 && strings(r[1]) && string(r[2]));
  return symbols.every(symbol) && tasks.every(task) &&
    fields(rules, ["contracts", "coverage", "dependencies", "implementation", "tests", "workloads"]) &&
    (rules.coverage === null || Number.isInteger(rules.coverage) && rules.coverage >= 0 && rules.coverage <= 100) &&
    strings(rules.dependencies) && typeof rules.implementation === "string" && /^[a-f0-9]{64}$/.test(rules.implementation) &&
    rules.contracts.every(rule) && rules.tests.every(rule) && rules.workloads.every(rule);
}

// Validate both private records against the already selected source. Exact
// re-encoding rejects duplicate keys, alternate spellings and extra records.
export async function restoreIndexEntry(output, file, text, pin = "") {
  try {
    pathOf(file);
    // A read-only candidate returns two length-prefixed fields.
    if (!string(text) || text.includes("\0") ||
        typeof output !== "string" || utf8.encode(output).length + 8 > (1 << 20)) throw Error();
    const bytes = utf8.encode(text);
    const sha256 = hex(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)));
    const header = `"${file}":"${sha256}"\n`;
    const entry = JSON.parse(output.slice(header.length, -1));
    const { symbols, tasks, rules } = entry;
    const metadata = { file, sha256, symbols, tasks, source: null, sourceBytes: bytes.length, rules };
    if ((pin !== "" && pin !== sha256) || !validReport(entry, file, bytes.length) ||
        output !== header + guestJSON(metadata) + "\n") throw Error();
    return header + guestJSON({ file, sha256, symbols, tasks, source: text, rules }) + "\n";
  } catch {
    throw Error("Invalid private index entry.");
  }
}

export async function indexSources(modules, disk, cwd, [, mode, root, selection]) {
  if (mode === "meta") throw Error("Invalid private index entry.");
  const snapshot = disk.toolset?.index ? disk.toolset : null;
  const dir = directory(disk, cwd, root);
  const prefix = dir ? dir + "/" : "";
  const pins = new Map();
  if (mode === "list") {
    for (const path of Object.keys(disk.files).sort())
      if (path.startsWith(prefix)) pins.set(path.slice(prefix.length), "");
  } else {
    for (const spec of selection.split("\n")) {
      const [file, pin, ...extra] = spec.split("@");
      pathOf(file);
      const old = pins.get(file);
      if (extra.length || pin === "" || (pin && old && old !== pin)) throw Error("PIN_MISMATCH");
      pins.set(file, pin || old || "");
    }
  }
  // Keep the index and its pins in selection order, relative to the root.
  await loadSources(disk, Array.from(pins.keys(), file => prefix + file));
  if (snapshot) await loadTools(disk, ["source", "compiler"]);
  const files = Object.create(null);
  for (const file of pins.keys()) {
    if (!Object.hasOwn(disk.files, prefix + file)) throw Error("File not found.");
    files[file] = disk.files[prefix + file];
  }
  // A private compiler shares a 1 MiB frame with its inputs. Resolve each
  // entry with the bundled parser on a view containing only selected files.
  // This view has no backing store from which to fetch an unselected import.
  const inputs = file => snapshot ? projectSources({ files }, modules, [file]) : files;
  // Pinned bound/check results have already passed candidate.rs validation.
  // Feed bundled results to the same validator in a request-local runtime.
  // Only the trusted runtime is instantiated, never the compiler's product.
  const checkedProduct = productValidator(modules.runtime, !!snapshot);
  if (mode === "duplicates") {
    if (selection.includes("@") || pins.size !== selection.split("\n").length)
      throw Error("Select distinct source paths without pins.");
    // Keep compiler outputs separate from the immutable selected sources.
    const analysis = { ...files };
    for (const [file, text] of Object.entries(files)) {
      if (!text.includes("import-source")) continue;
      const args = ["compiler.wasm", "bound", file, "-o", "result.wasm"];
      let result;
      try {
        result = compiler(modules, snapshot, args, await inputs(file), ["result.wasm"]);
      } catch (error) {
        // Unlinked drafts can still contain comparable local functions.
        if (error instanceof WebAssembly.RuntimeError || !error.message.includes("compiler:") ||
            error.message.startsWith("compiler: Invalid binding module.")) throw error;
        continue;
      }
      const bytes = result.writes.get("result.wasm");
      if (!checkedProduct(bytes)) throw Error("Invalid binding module.");
      analysis[file + ".bound"] = bytes;
    }
    return tool(modules, snapshot, "source", ["source.wasm", mode, selection], analysis, []).output;
  }
  // Only the exact bundled source tool on a private disk can omit the
  // redundant source copy. Pin its bytes across the asynchronous checks.
  const reader = snapshot && { source: snapshot.source };
  const compact = mode === "json" && reader && modules.sourceBytes?.length &&
    reader.source === encode(modules.sourceBytes);
  const parts = [];
  let size = 0;
  for (const [file, pin] of pins) {
    const args = ["source.wasm", "index-entry", file, compact ? "meta" : mode, pin];
    const text = files[file];
    const record = tool(modules, reader, "source", args, { [file]: text }, []).output;
    const output = compact ? await restoreIndexEntry(record, file, text, pin) : record;
    size += utf8.encode(output).length;
    if (size > 4 << 20) throw Error("Index exceeds 4 MiB.");
    parts.push(output);
    if (mode !== "list") {
      const args = ["compiler.wasm", "check", file, "-o", "result.wasm"];
      const { writes } = compiler(modules, snapshot, args, await inputs(file), ["result.wasm"]);
      if (!checkedProduct(writes.get("result.wasm"))) throw Error("Invalid index module.");
    }
  }
  const output = parts.join("");
  if (mode !== "json") return output;
  // A complete report can exceed the private interpreter's output cap.
  // The bundled joiner copies the records without executing their contents.
  return tool(modules, null, "source", ["source.wasm", "index-join", "parts"], { parts: output }, []).output;
}
