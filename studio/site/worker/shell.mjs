// The CLI owns parsing and dispatch. Only these precompiled modules are
// trusted WASI commands. User binaries run exclusively inside the interpreter.
import { executeWasi, invoke } from "./wasm.mjs";
import { snapshot, commit, parents, pathOf, DiskError, operate } from "./disk.mjs";
import { absolute, directory, entries, resolvePath, parent } from "./paths.mjs";
import { allowed } from "./access.mjs";

const encode = (bytes) => btoa(Array.from(bytes, (v) => String.fromCharCode(v)).join(""));
const decode = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
const utf8 = new TextEncoder();
function requireInput(ok, message) {
  if (!ok) throw new DiskError(message);
}

export async function shell(env, owner, body, modules) {
  const { raw, cwd = "", current = "" } = body;
  requireInput(
    typeof raw === "string" && !/[\r\n\0]/.test(raw) && utf8.encode(raw).length < 3584,
    "Enter one command of up to 3583 bytes.",
  );
  const disk = await snapshot(env.DB, owner);
  const { revision, files, directories } = disk;
  requireInput(revision === body.revision, "Disk changed. Reload before running.");
  requireInput(cwd === "" || directories.includes(cwd), "Directory not found.");
  if (current) pathOf(current);
  const artifacts = (disk.artifacts ??= {});
  const resolve = (path) => resolvePath(disk, cwd, path);
  const pending = new Map();
  const result = { revision, output: "", passed: true };
  let changed = false,
    compute = false;
  const binary = (path) => {
    requireInput(
      path.endsWith(".wasm") && (pending.has(path) || Object.hasOwn(artifacts, path)),
      "Module not found.",
    );
    return pending.get(path) ?? decode(artifacts[path]);
  };

  function tools(args) {
    const op = args[1];
    let names = [];
    if (op === "ls") {
      const dir = args.length > 2 ? directory(disk, cwd, args[2]) : cwd;
      names = entries(disk, dir);
      for (const path of Object.keys(artifacts)) if (parent(path) === dir) names.push(path.split("/").pop());
      names.sort();
    } else {
      for (let i = 2; i < args.length; i++) args[i] = resolve(args[i]);
    }
    const source = args[2],
      to = args[3];
    if (op === "cp") {
      requireInput(!body.dirty, "Save edits before copying files.");
      pathOf(source);
      pathOf(to);
      requireInput(!directories.includes(to) && !Object.hasOwn(files, to), "Destination exists.");
    }
    const input =
      op === "cat" && source?.endsWith(".json") && Object.hasOwn(artifacts, source)
        ? { [source]: new TextDecoder().decode(decode(artifacts[source])) }
        : files;
    const run = executeWasi(modules.tools, args, input, "", null, {
      names,
      outputs: op === "cp" ? [to] : [],
    });
    result.output = run.output;
    if (op === "cp") {
      parents(to, files, directories);
      files[to] = new TextDecoder().decode(run.writes.get(to));
      result.open = to;
      changed = true;
    }
  }

  function compiler(args, temporary) {
    const test = args[1] === "test";
    const i = test ? 3 : 2;
    const src = pathOf(resolve(args[i]));
    const out = pathOf(resolve(args[i + 2]), true);
    requireInput(out.endsWith(".wasm"), "Choose a .wasm output.");
    const outputs = [out];
    args[i] = src;
    args[i + 2] = out;
    if (args[i + 4]) {
      const report = pathOf(resolve(args[i + 4]), true);
      requireInput(report.endsWith(".json"), "Choose a .json report.");
      outputs.push(report);
      args[i + 4] = report;
    }
    const { writes } = executeWasi(modules.compiler, args, files, "", null, { outputs });
    for (const [path, bytes] of writes) {
      requireInput(!pending.has(path), "Outputs must be distinct.");
      pending.set(path, bytes);
      if (!temporary) {
        parents(path, files, directories);
        artifacts[path] = encode(bytes);
        changed = true;
      }
    }
    result.output = "OK · " + pending.get(out).length + " bytes";
    if (!temporary && !test) result.download = { path: out, wasm: artifacts[out] };
  }

  // First collect the bounded launch sequence. This lets the async host
  // reserve compute quota before starting any child or publishing changes.
  const calls = [];
  try {
    const args = current ? ["watt.wasm", "--editor", "/home/" + current] : ["watt.wasm"];
    result.output = executeWasi(modules.watt, args, {}, raw + "\n", null, {
      launch: (mode, args) => calls.push([mode, args]),
    }).output;
    for (const [mode, args] of calls) {
      const kind = mode & 3;
      if (kind === 3) {
        const [op, name] = args;
        if (op === "pwd" || op === "cd") {
          requireInput(args.length <= (op === "pwd" ? 1 : 2), "Expected one directory.");
          const next = op === "pwd" ? cwd : name ? directory(disk, cwd, name) : "";
          return { ...result, cwd: next, output: absolute(next) };
        }
        if (op === "mkdir" || op === "rmdir") {
          requireInput(args.length === 2, "Expected one directory.");
          const path = resolve(name);
          requireInput(
            path && !(op === "rmdir" && (cwd === path || cwd.startsWith(path + "/"))),
            "Cannot remove working directory.",
          );
          return { ...result, ...(await operate(env, owner, op, { path, revision }, modules)) };
        }
        result.intent = args;
        continue;
      }
      if (kind === 0 && args[0] === "tools.wasm") {
        tools(args);
        continue;
      }
      if (!compute) {
        if (body.dirty) return { save: true };
        requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
        compute = true;
      }
      if (kind === 0 && args[0] === "source.wasm") {
        const path = pathOf(resolve(args[2]));
        args[2] = path;
        // Only a formatter followed by a validation build can write.
        // Direct exec gets a read-only snapshot.
        const outputs = calls.length === 2 && calls[1][0] === 4 ? [path] : [];
        const run = executeWasi(modules.source, args, files, "", null, { outputs });
        result.output = run.output;
        if (run.writes.has(path)) {
          const bytes = run.writes.get(path);
          requireInput(bytes.length <= 196608, "Formatted source exceeds 192 KiB.");
          files[path] = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
          result.open = path;
          changed = true;
        }
        continue;
      }
      if (kind === 0) {
        requireInput(args[0] === "compiler.wasm", "This host only launches the bundled compiler and tools.");
        compiler(args, mode >= 4);
      } else {
        const path = resolve(args[0]);
        if (kind === 2) delete result.download;
        result.output =
          kind === 2
            ? invoke(modules.runtime, binary(resolve(args[1])), binary(path))
            : invoke(modules.runtime, binary(path), undefined, args.slice(1).join(" ") || "main");
        result.passed = !/^Error:|^FAIL /m.test(result.output);
      }
    }
  } catch (e) {
    throw new DiskError(e.message.slice(0, 600));
  }
  if (changed && result.passed) Object.assign(result, await commit(env.DB, owner, disk));
  return result;
}
