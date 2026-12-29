// Studio sends only the named inputs, never a disk snapshot, to the provider.
import { commit, DiskError, pathOf, snapshot, loadSources, loadArtifacts } from "./disk.mjs";
import { ask, compile, invoke, executeWasi } from "./wasm.mjs";
import { digest } from "./access.mjs";
import { parent } from "./paths.mjs";
import { build, buildWithOrigin, compiler, cover, decode, encode } from "./toolset.mjs";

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

// Preview evidence and edit checks remain incomplete. See BACKLOG.md WATT-039.
// Keep network permission on the host and refuse writes from model output.
export async function author(db, owner, body, modules, send, model, reserve) {
  const disk = await snapshot(db, owner, []);
  const { files, revision, directories } = disk;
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
    await loadSources(disk, [path]);
    const selection = excerpt(modules, read(path), question, lines);
    // The WATT selector already produced a complete single-line request.
    // Avoid truncating it through the interactive ask command's line buffer.
    const size = new TextEncoder().encode(selection.prompt).length;
    const limit = modules.source.explainLimit ?? 8192;
    requireInput(size > 0 && size <= limit, `WATT_EXPLAIN_BYTES: need ${size} bytes, allowed ${limit} bytes.`);
    const answer = await send(selection.prompt);
    const received = new TextEncoder().encode(answer).length;
    const allowed = modules.explainReplyBytes ?? 32768;
    requireInput(received <= allowed, `WATT_EXPLAIN_REPLY_BYTES: received ${received} bytes, allowed ${allowed} bytes.`);
    const explanation = answer.trim();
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
  const select = async (name, pin = "") => {
    pathOf(name);
    requireInput(!Object.hasOwn(inputs, name), "Repeated source file.");
    await loadSources(disk, [name]);
    const text = read(name);
    inputs[name] = text;
    parts += sourceTool(["index-entry", name, "json", pin], { [name]: text });
    requireInput(parts.length <= 8192, "Agent input exceeds 8 KiB. Select fewer files.");
  };
  if (optimize) await select(path);
  for (const spec of use) {
    requireInput(typeof spec === "string", "Invalid library path.");
    const [name, pin, ...extra] = spec.split("@");
    requireInput(!extra.length && pin !== "" && !pin?.includes("\0"), "PIN_MISMATCH");
    await select(name, pin);
  }
  if (suite !== undefined) await select(suite);
  const prompt = sourceTool(["author", "parts", action, path, suite ?? "", "task"], { parts, task: question });
  // Compile the immutable checks before charging for the request.
  const original = optimize ? build(modules, null, inputs, path, true) : null;
  const external = suite ? compile(modules.compiler, inputs, suite, true) : null;
  const { iterations = 1, session, resume = false } = body;
  requireInput(
    Number.isInteger(iterations) && iterations >= 1 && iterations <= 32 &&
      typeof resume === "boolean" && (!resume || session !== undefined),
    "Choose 1 to 32 iterations and a session file to resume.",
  );
  const fingerprint = await digest(JSON.stringify(["studio", model]));
  let state = "";
  if (session !== undefined) {
    pathOf(session, true);
    requireInput(session.endsWith(".json") && !directories.includes(session) &&
      (!parent(session) || directories.includes(parent(session))), "Choose an existing folder and a .json session file.");
    const artifacts = (disk.artifacts ??= {});
    requireInput(Object.hasOwn(artifacts, session) === resume, "Choose a new session or use --resume with an existing file.");
    if (resume) await loadArtifacts(disk, [session]);
    if (resume) state = new TextDecoder("utf-8", { fatal: true }).decode(decode(artifacts[session]));
  }
  async function save(next) {
    state = next;
    if (session === undefined) return;
    disk.artifacts[session] = encode(new TextEncoder().encode(state));
    disk.revision = (await commit(db, owner, disk)).revision;
  }
  // The trusted guest validates checkpoints and decides when to stop.
  // Never send a saved file or a compiler diagnostic as model feedback.
  const turn = (operation, reply) => {
    try {
      return sourceTool(["turn", "prompt", fingerprint, String(iterations), operation],
        { prompt, state, reply }).split("\n");
    } catch (error) {
      if (error.message.includes("STALE_SESSION"))
        throw new DiskError("STALE_SESSION: changed inputs, invalid state or completed preview.");
      throw error;
    }
  };
  let operation = resume ? "resume" : "start";
  let reply = "";
  let failure;
  for (;;) {
    const [reservation, request] = turn(operation, reply);
    if (!request) throw failure ?? new DiskError("BUDGET_EXHAUSTED: increase --iterations to resume.");
    await reserve?.();
    await save(reservation);
    // Transport failures stop immediately. Retrying them could double bill.
    reply = await ask(modules.ask, request, send);
    let preview;
    try {
      const source = sourceTool(["draft", "reply"], { reply });
      preview = checkDraft(modules, inputs, path, source, original, external);
    } catch (error) {
      failure = error;
      operation = "retry";
      continue;
    }
    const [done] = turn("pass", "");
    await save(done);
    return { ...preview, revision: disk.revision, attempts: JSON.parse(done).attempts };
  }
}

function checkDraft(modules, inputs, path, source, original, external) {
  const draft = { ...inputs, [path]: source };
  // Independent suites need the draft's policy too. Keep this temporary
  // section out of the production byte count shown in the preview.
  const independent = original || external;
  const target = independent &&
    compiler(modules, null, ["compiler.wasm", "target", path, "-o", "tmp.wasm"], draft, ["tmp.wasm"]);
  const { binary, suite: inline, origin } = target
    ? { binary: target.writes.get("tmp.wasm"), origin: target.origin }
    : buildWithOrigin(modules, null, draft, path, true);
  const checks = [];
  if (original) checks.push(original.suite);
  if (inline) checks.push(inline);
  if (external) checks.push(external);
  const results = [];
  let probes;
  const measure = () => (probes ??= cover(modules, null, draft, path));
  for (const test of checks) {
    const log = invoke(modules.runtime, binary, test, "", undefined, measure, origin);
    requireInput(/^PASS /.test(log) && !/^FAIL /m.test(log), "Draft rejected by tests. " + log.slice(0, 400));
    results.push(log);
  }
  const size = independent && probes ? compile(modules.compiler, draft, path).length : binary.length;
  const before = original ? original.binary.length + " → " : "";
  return {
    source,
    path,
    output:
      results.join("\n") +
      "\nWasm bytes: " +
      before +
      size +
      "\nPreview only. Review before saving.",
  };
}
