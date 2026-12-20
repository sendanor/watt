// Studio sends only the named inputs, never a disk snapshot, to the provider.
import { DiskError, pathOf, snapshot } from "./disk.mjs";
import { ask, compile, invoke, executeWasi } from "./wasm.mjs";
import { build, compiler, cover } from "./toolset.mjs";

function requireInput(ok, message) {
  if (!ok) throw new DiskError(message);
}

// Only the bundled selector can prepare a billable request. Its scratch
// disk contains exactly the selected text and the user's question.
function excerpt(modules, input, question, lines) {
  requireInput(
    lines === undefined || (typeof lines === "string" && lines.length > 0 && lines.length <= 32 && !lines.includes("\0")),
    "Invalid source line range.",
  );
  try {
    const args = ["source.wasm", "explain", "input", lines ?? "", "question"];
    const { output } = executeWasi(modules.source, args, { input, question }, "", null, { outputs: [] });
    const split = output.indexOf("\n");
    return { lines: output.slice(0, split), prompt: output.slice(split + 1) };
  } catch (e) {
    throw new DiskError(e.message);
  }
}

// TODO(portability): Add iterative retries, evidence and workload comparisons to WATT previews.
// Keep network permission on the host and refuse writes from model output.
export async function author(db, owner, body, modules, send) {
  const { files, revision, directories } = await snapshot(db, owner);
  const { action, path, question = "", lines, suite, use = [] } = body;
  requireInput(revision === body.revision, "Disk changed. Reload before sending source.");
  requireInput(
    typeof question === "string" && Array.isArray(use) && use.length <= 8,
    "Invalid agent arguments.",
  );
  const read = (name) => {
    requireInput(typeof name === "string" && Object.hasOwn(files, name), "Source file not found.");
    return files[name];
  };
  if (action === "explain") {
    requireInput(!use.length && suite === undefined, "Explain accepts a single source.");
    const selection = excerpt(modules, read(path), question, lines);
    const explanation = await ask(modules.ask, selection.prompt, send);
    const report = { path, revision: String(revision), lines: selection.lines, explanation };
    return { output: body.json === true ? JSON.stringify(report) : explanation };
  }
  const optimize = action === "optimize";
  pathOf(path);
  if (!optimize)
    requireInput(
      action === "generate" && !Object.hasOwn(files, path) && !directories.includes(path),
      "Choose a task and a new output file.",
    );
  // A candidate may import only the explicitly selected libraries.
  // Never give model-written code the rest of the user's disk.
  const inputs = Object.create(null);
  const sourceTool = (args, input) =>
    executeWasi(modules.source, ["source.wasm", ...args], input, "", null, { outputs: [] }).output;
  let parts = "";
  const select = (name, pin = "") => {
    pathOf(name);
    requireInput(!Object.hasOwn(inputs, name), "Repeated source file.");
    const text = read(name);
    inputs[name] = text;
    parts += sourceTool(["index-entry", name, "json", pin], { [name]: text });
    requireInput(parts.length <= 8192, "Agent input exceeds 8 KiB. Select fewer files.");
  };
  if (optimize) select(path);
  for (const spec of use) {
    requireInput(typeof spec === "string", "Invalid library path.");
    const [name, pin, ...extra] = spec.split("@");
    requireInput(!extra.length && pin !== "" && !pin?.includes("\0"), "PIN_MISMATCH");
    select(name, pin);
  }
  if (suite !== undefined) select(suite);
  const prompt = sourceTool(["author", "parts", action, path, suite ?? "", "task"], { parts, task: question });
  // Compile the immutable checks before charging for the request.
  const original = optimize ? build(modules, null, inputs, path, true) : null;
  const external = suite ? compile(modules.compiler, inputs, suite, true) : null;
  const reply = await ask(modules.ask, prompt, send);
  const source = sourceTool(["draft", "reply"], { reply });
  const draft = { ...inputs, [path]: source };
  // Independent suites need the draft's policy too. Keep this temporary
  // section out of the production byte count shown in the preview.
  const independent = optimize || suite;
  const { binary, suite: inline } = independent
    ? { binary: compiler(modules, null, ["compiler.wasm", "target", path, "-o", "tmp.wasm"], draft, ["tmp.wasm"]).writes.get("tmp.wasm") }
    : build(modules, null, draft, path, true);
  const checks = [];
  if (original) checks.push(original.suite);
  if (inline) checks.push(inline);
  if (external) checks.push(external);
  const results = [];
  let probes;
  const measure = () => (probes ??= cover(modules, null, draft, path));
  for (const test of checks) {
    const log = invoke(modules.runtime, binary, test, "", undefined, measure);
    requireInput(/^PASS /.test(log) && !/^FAIL /m.test(log), "Draft rejected by tests. " + log.slice(0, 400));
    results.push(log);
  }
  const size = independent && probes ? compile(modules.compiler, draft, path).length : binary.length;
  const before = original ? original.binary.length + " → " : "";
  return {
    source,
    path,
    revision,
    output:
      results.join("\n") +
      "\nWasm bytes: " +
      before +
      size +
      "\nPreview only. Review before saving.",
  };
}
