// Only the trusted shell plan selects files. A profile may change its
// report, but cannot add an import, open another disk or publish artifacts.
import { directory } from "./paths.mjs";
import { pathOf } from "./disk.mjs";
import { compiler, tool } from "./toolset.mjs";

export function indexSources(modules, disk, cwd, [, mode, root, selection]) {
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
  // The entire disk already fits the native 1 MiB source budget. Keep
  // imports relative to the selected root, without implicit dependencies.
  const files = Object.create(null);
  for (const file of pins.keys()) {
    if (!Object.hasOwn(disk.files, prefix + file)) throw Error("File not found.");
    files[file] = disk.files[prefix + file];
  }
  if (mode === "duplicates") {
    if (selection.includes("@") || pins.size !== selection.split("\n").length)
      throw Error("Select distinct source paths without pins.");
    return tool(modules, snapshot, "source", ["source.wasm", mode, selection], files, []).output;
  }
  const parts = [];
  let size = 0;
  for (const [file, pin] of pins) {
    const args = ["source.wasm", "index-entry", file, mode, pin];
    const { output } = tool(modules, snapshot, "source", args, { [file]: files[file] }, []);
    size += new TextEncoder().encode(output).length;
    if (size > 4 << 20) throw Error("Index exceeds 4 MiB.");
    parts.push(output);
    if (mode !== "list") {
      const args = ["compiler.wasm", "check", file, "-o", "result.wasm"];
      const { writes } = compiler(modules, snapshot, args, files, ["result.wasm"]);
      if (!WebAssembly.validate(writes.get("result.wasm"))) throw Error("Invalid index module.");
    }
  }
  const output = parts.join("");
  if (mode !== "json") return output;
  // A complete report can exceed the private interpreter's output cap.
  // The bundled joiner copies the records without executing their contents.
  return tool(modules, null, "source", ["source.wasm", "index-join", "parts"], { parts: output }, []).output;
}
