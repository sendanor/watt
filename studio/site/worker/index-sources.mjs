// Only the trusted shell plan selects files. A profile may change its
// report, but cannot add an import, open another disk or publish artifacts.
import { directory } from "./paths.mjs";
import { pathOf, loadSources, loadTools, projectSources } from "./disk.mjs";
import { compiler, tool } from "./toolset.mjs";

export async function indexSources(modules, disk, cwd, [, mode, root, selection]) {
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
  const selected = {
    files,
    directories: disk.directories.filter(path => path.startsWith(prefix)).map(path => path.slice(prefix.length)),
  };
  const inputs = file => snapshot ? projectSources(selected, modules, [file]) : files;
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
        if (error instanceof WebAssembly.RuntimeError || !error.message.includes("compiler:")) throw error;
        continue;
      }
      const bytes = result.writes.get("result.wasm");
      if (!WebAssembly.validate(bytes)) throw Error("Invalid binding module.");
      analysis[file + ".bound"] = bytes;
    }
    return tool(modules, snapshot, "source", ["source.wasm", mode, selection], analysis, []).output;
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
      const { writes } = compiler(modules, snapshot, args, await inputs(file), ["result.wasm"]);
      if (!WebAssembly.validate(writes.get("result.wasm"))) throw Error("Invalid index module.");
    }
  }
  const output = parts.join("");
  if (mode !== "json") return output;
  // A complete report can exceed the private interpreter's output cap.
  // The bundled joiner copies the records without executing their contents.
  return tool(modules, null, "source", ["source.wasm", "index-join", "parts"], { parts: output }, []).output;
}
