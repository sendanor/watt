import { collectCounters, encodeProfile, profileDetails, readLocations } from "./pprof.mjs";
import { candidate, evaluate, invoke, stripCustom } from "./wasm.mjs";
import { dispatch, libraryCommand, tool, compiler as compileWith, encode, decode } from "./toolset.mjs";
import { editablePath, snapshot, loadTools, loadSources, loadArtifacts, projectSources, commit, localMain, diskToken, parents, pathOf, DiskError, operate, maxSourceBytes, validateText } from "./disk.mjs";
import { absolute, directory, entries, resolvePath, parent } from "./paths.mjs";
import { indexSources } from "./index-sources.mjs";
import { openMount, readMount, readMounted, replaceEntries } from "./mount.mjs";
import { benchmark, measurementLine } from "./benchmark.mjs";
import { allowed } from "./access.mjs";

const utf8 = new TextEncoder();
function requireInput(ok, message) {
  if (!ok) throw new DiskError(message);
}

function compilerMessage(error) {
  const message = String(error.message).trim();
  return message && !message.includes("\0") && utf8.encode(message).length <= 1024
    ? message : "Compiler rejected source";
}

// WATT writes a single JSON line of direct source imports before any
// expanded text. The body can contain arbitrary line breaks.
function queryRecord(output) {
  if (!output.startsWith("D")) return { edges: [], body: output };
  const end = output.indexOf("\n");
  requireInput(end > 1, "Missing import list terminator.");
  const edges = JSON.parse(output.slice(1, end));
  requireInput(Array.isArray(edges) && edges.every(edge => typeof edge === "string"), "Invalid source imports.");
  return { edges, body: output.slice(end + 1) };
}

export async function shell(env, owner, body, modules, localRun) {
  const { raw, cwd = "", current = "" } = body;
  requireInput(
    typeof raw === "string" && !/[\r\n\0]/.test(raw) && utf8.encode(raw).length < 3584,
    "Enter one command of up to 3583 bytes.",
  );
  // Use only the bundled WATT launch plan for I/O selection. A pinned
  // replacement still goes through the normal capability checks below.
  const argv = current ? ["watt.wasm", "--editor", "/home/" + current] : ["watt.wasm"];
  if (current) editablePath(current);
  const disk = await snapshot(env.DB, owner, []);
  const { revision, files, directories } = disk;
  requireInput(revision === body.revision, "Disk changed. Reload before running.");
  requireInput(cwd === "" || directories.includes(cwd), "Directory not found.");
  await loadTools(disk, ["shell"]);
  const { toolset } = disk;
  // A null placeholder reserves a name but never crosses a guest ABI.
  const loaded = entries => Object.fromEntries(Object.entries(entries).filter(([, value]) => value !== null));
  const artifacts = (disk.artifacts ??= {});
  const resolve = (path) => resolvePath(disk, cwd, path);
  const pending = new Map();
  // Keep the sources granted by this command for a subsequent coverage
  // request. A legacy disk row may already have every source in memory.
  const compilerInputs = Object.create(null);
  let testOrigin;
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

  async function transfer(args) {
    requireInput((args.length === 5 || args.length === 6) && !body.dirty, "Save edits before copying files.");
    const [, op, from, dest, pin, selector] = args;
    const root = selector === undefined ? "" : resolvePath(disk, cwd, selector, true);
    requireInput(selector === undefined || root, "Select a disk under /home.");
    const target = root ? dest.replace(/^\/home\//, "") : resolve(dest);
    const view = root ? await openMount(disk, root, false, name => name === target) : null;
    const current = view?.revision ?? await diskToken(disk);
    requireInput(!pin || pin === current, "Stale or invalid disk revision.");
    const source = resolve(from);
    const artifact = Object.hasOwn(artifacts, source);
    const entries = artifact ? artifacts : files;
    pathOf(source, artifact);
    requireInput(Object.hasOwn(entries, source), "Source file not found.");
    const image = view?.tail !== undefined;
    const to = view && !image ? root + "/files/" + target : target;
    if (!image) {
      pathOf(to, artifact);
      requireInput(!artifact || to.endsWith(source.slice(source.lastIndexOf("."))), "Keep the artifact extension.");
      requireInput(!directories.includes(to) && !Object.hasOwn(artifact ? files : artifacts, to), "Destination conflict.");
    }
    await (artifact ? loadArtifacts : loadSources)(disk, view ? [source] : [source, to]);
    const bytes = artifact ? decode(entries[source]) : utf8.encode(entries[source]);
    const old = view ? view.files[target] : Object.hasOwn(entries, to)
      ? (artifact ? decode(entries[to]) : utf8.encode(entries[to])) : undefined;
    const same = old?.length === bytes.length && old.every((v, i) => v === bytes[i]);
    const names = [current, String(old?.length ?? 0), String(bytes.length), old ? String(Number(same)) : ""];
    // Two identically named paths on different disks must still be copied.
    const input = view ? (target.startsWith("input") ? "source" : "input") : source;
    const run = tool(modules, toolset, "tools", ["tools.wasm", op, input, target, pin],
      { [input]: bytes }, input === target ? [] : [target], names);
    result.output = run.output;
    if (input === target) return;
    const copy = run.writes.get(target);
    requireInput(copy?.length === bytes.length && copy.every((v, i) => v === bytes[i]), "Disk copy changed the source bytes.");
    if (image) {
      const sealed = encode(await replaceEntries(view, [[target, copy]]));
      await commit(env.DB, owner, disk, { ...disk, artifacts: { ...artifacts, [root]: sealed } });
      if (op === "put" && !same) {
        artifacts[root] = sealed;
        result.download = { path: root, wasm: sealed };
        changed = true;
      }
      return;
    }
    const dirs = [...directories];
    parents(to, { ...files, ...artifacts }, dirs);
    const next = { ...disk, directories: dirs, [artifact ? "artifacts" : "files"]: { ...entries, [to]: entries[source] } };
    if (op === "preview") {
      await commit(env.DB, owner, disk, next);
      return;
    }
    if (!same) {
      entries[to] = entries[source];
      directories.splice(0, directories.length, ...dirs);
      changed = true;
      if (!artifact) result.open = to;
    }
  }

  // Expose only selected input bytes. The guest owns the image format.
  async function createDisk(args) {
    requireInput(!body.dirty, "Save edits before creating a disk.");
    const [target, ...sources] = args.slice(2).map(name => pathOf(resolvePath(disk, cwd, name, true), true));
    await loadSources(disk, sources);
    await loadArtifacts(disk, sources);
    const workspace = { ...files, ...artifacts };
    const tree = args[1] === "tree";
    requireInput(tree || !/\.(wat|watt|wasm|json|pb)$/.test(target), "Use a disk image name such as demo.wdisk.");
    requireInput(!Object.hasOwn(workspace, target) && !directories.includes(target), "Disk destination exists.");
    parents(target, workspace, directories);
    const inputs = Object.fromEntries(sources.map(name => {
      requireInput(Object.hasOwn(workspace, name), "Source file not found.");
      return [name, Object.hasOwn(files, name) ? utf8.encode(files[name]) : decode(artifacts[name])];
    }));
    if (tree) {
      const base = pathOf(target + "/files", true);
      const marker = target + "/.watt-disk";
      requireInput(marker.length <= 128, "Directory path too long.");
      const paths = sources.map(name => pathOf(base + "/" + name.split("/").pop(), true));
      const run = tool(modules, toolset, "tools", ["tools.wasm", "tree", target, ...sources],
        inputs, [marker, ...paths]);
      // A private tool can only publish exact copies and the format marker.
      const same = (path, expected) => {
        const data = run.writes.get(path);
        return data?.length === expected.length && data.every((v, i) => v === expected[i]);
      };
      requireInput(same(marker, utf8.encode("WATT files 1\n")), "Invalid directory disk marker.");
      requireInput(new Set(paths).size === paths.length, "Duplicate disk file.");
      directories.push(target, base);
      artifacts[marker] = encode(run.writes.get(marker));
      for (const [i, path] of paths.entries()) {
        const source = sources[i];
        requireInput(same(path, inputs[source]), "Directory copy changed the source bytes.");
        const entries = Object.hasOwn(files, source) ? files : artifacts;
        entries[path] = entries[source];
      }
      changed = true;
      return;
    }
    const run = tool(modules, toolset, "tools", ["tools.wasm", "create", target, ...sources], inputs, [target], []);
    const bytes = run.writes.get(target);
    requireInput(bytes, "Missing disk image.");
    const sealed = new Uint8Array(bytes.length + 32);
    sealed.set(bytes);
    sealed.set(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), bytes.length);
    Object.defineProperty(artifacts, target, { value: encode(sealed), enumerable: true, writable: true, configurable: true });
    result.download = { path: target, wasm: artifacts[target] };
    changed = true;
  }

  async function tools(args) {
    if (args[1] === "create" || args[1] === "tree") return createDisk(args);
    const op = args[1];
    if (op === "mount") {
      const root = resolvePath(disk, cwd, args[2], true);
      requireInput(root || args[2] === "/home", "Select a disk under /home.");
      const view = await readMount(disk, root, args[3], args[4]);
      result.output = tool(modules, toolset, "tools", ["tools.wasm", ...view.args], view.files, [], view.names).output;
      return;
    }
    if (op === "put" || op === "preview") return transfer(args);
    let names = [];
    if (op === "snapshot") {
      await loadSources(disk, Object.keys(files));
      names = [await diskToken(disk), ...Object.keys(files).sort()];
    } else if (op === "list") {
      names = [...Object.keys(files), ...Object.keys(artifacts)].sort();
    } else if (op === "ls") {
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
    if (op === "cat" || op === "cp") {
      await loadSources(disk, [source]);
      if (op === "cat") await loadArtifacts(disk, [source]);
    }
    const input =
      op === "cat" && (source?.endsWith(".json") || source?.endsWith("/.watt-disk")) && Object.hasOwn(artifacts, source)
        ? { [source]: new TextDecoder().decode(decode(artifacts[source])) }
        : loaded(files);
    const run = tool(modules, toolset, "tools", args, input, op === "cp" ? [to] : [], names);
    result.output = run.output;
    if (op === "cp") {
      parents(to, files, directories);
      files[to] = new TextDecoder("utf-8", { fatal: true }).decode(run.writes.get(to));
      validateText(files[to]);
      result.open = to;
      changed = true;
    }
  }

  const sourceDecoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  // Resolve each edge in its own mount and grant one input at a time.
  // A missing mounted source must never fall back to the parent disk.
  async function prepareImports(imports, entry, edges, view) {
    const scope = view ? { directories: [...view.directories] } : disk;
    const seen = new Set([entry]);
    const queue = [[entry, edges]];
    for (const [file, names, origin] of queue) {
      for (const [index, name] of names.entries()) {
        const via = origin ?? index + 1;
        if (name.startsWith("/") || !/\.watt?$/.test(name)) continue;
        let path;
        try {
          path = resolvePath(scope, parent(file), name, true);
        } catch {
          // Leave malformed and missing imports to the compiler.
          continue;
        }
        if (!Object.hasOwn(imports, path) || seen.has(path)) continue;
        seen.add(path);
        requireInput(seen.size <= 64, "Query source limit exceeded.");
        if (imports[path] === null) {
          if (view) imports[path] = sourceDecoder.decode(await readMounted(disk, view, path));
          else {
            await loadSources(disk, [path]);
            imports[path] = files[path];
          }
        }
        const input = { [path]: imports[path] };
        const args = ["source.wasm", "dependency-input", path];
        const record = queryRecord(tool(modules, toolset, "source", args, input, []).output);
        if (record.body.startsWith("E")) throw new DiskError(path + ": " + record.body.slice(1) + "\nvia import-source #" + via);
        requireInput(!record.body || record.body.startsWith("T"), "Invalid query preparation record.");
        if (record.body) imports[path] = record.body.slice(1);
        queue.push([path, record.edges, via]);
      }
    }
  }

  function rootedCompile(args, temporary) {
    return args[5] === "--root" && (args[1] === "build" || temporary && args[1] === "check");
  }

  function compiler(args, temporary, candidatePath) {
    requireInput(args[1] !== "check" || temporary, "Source checks need temporary output.");
    const strip = !temporary && args[1] === "build" && args[3] === "-o" &&
      (args.length === 6 || args.length === 8) && args.at(-1) === "--strip-custom";
    if (strip) args.pop();
    const i = ["test", "bench"].includes(args[1]) ? 3 : 2;
    const src = pathOf(resolve(args[i]), args[1] === "bench" && args[6] === "--suite");
    const out = pathOf(resolve(args[i + 2]), true);
    requireInput(out.endsWith(".wasm"), "Choose a .wasm output.");
    requireInput(src !== out, "Choose a separate output for the source.");
    // Keep workspace-relative names for imports and diagnostics. Filter
    // before either the bundled or a user-selected compiler gets the files.
    let sources = compilerInputs;
    if (rootedCompile(args, temporary)) {
      const root = resolvePath(disk, cwd, args[6], true);
      requireInput(!root || directories.includes(root), "Source directory not found.");
      if (root) {
        const prefix = root + "/";
        requireInput(src.startsWith(prefix), "Source outside build root.");
        sources = Object.fromEntries(Object.entries(sources).filter(([key]) => key.startsWith(prefix)));
      }
      args.length = 5;
    }
    const outputs = [out];
    args[i] = src;
    args[i + 2] = out;
    for (let j = i + 3; j < args.length; j += 2) {
      if (args[j] === "--suite") {
        args[j + 1] = pathOf(resolve(args[j + 1]));
        continue;
      }
      const path = pathOf(resolve(args[j + 1]), true);
      const extension = args[j] === "--module" ? ".wasm" : ".json";
      requireInput(path.endsWith(extension), "Choose a " + extension + " output.");
      requireInput(!outputs.includes(path), "Outputs must be distinct.");
      outputs.push(path);
      args[j + 1] = path;
    }
    requireInput(!outputs.includes(candidatePath), "Choose a separate output for the compiler.");
    const override = candidatePath ? decode(artifacts[candidatePath]) : undefined;
    const { writes, origin } = compileWith(modules, toolset, args, sources, outputs, override, strip);
    if (strip) writes.set(out, stripCustom(modules.runtime, writes.get(out)));
    // The shell can request a probe or a separate suite between the
    // implementation build and the test. Neither replaces that object.
    // The final launch must still present the exact pending outputs.
    const probes = temporary && args[1] === "cover";
    const suiteOnly = temporary && testOrigin?.target && args[1] === "test" && !args.includes("--module");
    if (!probes && !suiteOnly) testOrigin = temporary || origin?.suite ? origin : undefined;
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
    if (!temporary) result.download = { path: out, wasm: artifacts[out] };
  }

  // The trusted WATT plan selects the disk. Only that snapshot reaches
  // Wasmi, even when the workspace contains another module of the same name.
  async function wasi(args, mode) {
    const mounted = mode !== 9, folder = mode === 11;
    const stdin = body.stdin ?? "";
    requireInput(typeof stdin === "string" && utf8.encode(stdin).length <= 65536, "Use up to 64 KiB of WASI input.");
    const selector = mounted ? args.shift() : null;
    if (folder) requireInput(!selector.startsWith("/") || /^\/home(?:\/|$)/.test(selector), "Only /home is mounted.");
    const root = mounted ? resolvePath(disk, cwd, selector, true) : "";
    requireInput(!mounted || root || selector === "/home" || folder, "Select a disk under /home.");
    const view = mounted ? await openMount(disk, root, folder) : null;
    const path = mode === 10 ? args[0].replace(/^\/home\//, "") : resolve(args[0]);
    if (mode !== 10) await loadArtifacts(disk, [path]);
    const code = mode === 10 ? view.files[path] : binary(path);
    requireInput(path.endsWith(".wasm") && code, "WASI command not found.");
    const argv = [path.split("/").pop(), ...args.slice(1)];
    const { stdout, stderr, status, writes } = candidate(modules.runtime, code, argv,
      view?.files ?? {}, [], mounted ? 6 : 5, stdin, [...(view?.directories ?? [])]);
    const output = stdout + stderr + (status ? "\nExit status " + status : "");
    Object.assign(result, { stdout, stderr, status, output, passed: status === 0 });
    if (!mounted || status || !writes.size) return;
    for (const [name, data] of writes) {
      const old = view.files[name];
      if (old?.length === data.length && old.every((v, i) => data[i] === v)) writes.delete(name);
    }
    if (!writes.size) return;
    await publishMounted(root, view, writes, folder);
  }

  async function publishMounted(root, view, writes, folder = false) {
    if (view.tail !== undefined) {
      artifacts[root] = encode(await replaceEntries(view, writes));
      result.download = { path: root, wasm: artifacts[root] };
    } else {
      const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
      for (const [name, data] of writes) {
        const to = pathOf(root ? root + (folder ? "/" : "/files/") + name : name, true);
        requireInput(!directories.includes(to), "A directory blocks this path.");
        parents(to, { ...files, ...artifacts }, directories);
        if (/\.watt?$/.test(to) && !Object.hasOwn(artifacts, to)) {
          const source = decoder.decode(data);
          validateText(source);
          files[to] = source;
        } else {
          Object.defineProperty(artifacts, to, { value: encode(data), enumerable: true, writable: true, configurable: true });
        }
      }
    }
    changed = true;
  }

  // First collect the bounded launch sequence. This lets the async host
  // reserve compute quota before starting any child or publishing changes.

  try {
    if (toolset) {
      requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
      compute = true;
    }
    const { output, calls } = dispatch(modules, toolset, argv, raw + "\n");
    result.output = output;
    if (output.startsWith('{"kind":"diagnostic"')) result.passed = false;
    for (const [mode, args] of calls) {
      const kind = mode & 3;
      if (mode === 3) {
        const [op, name] = args;
        if (op === "lsp") {
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          await loadSources(disk, Object.keys(files).filter(path => /\.watt?$/.test(path)));
          await loadTools(disk, ["source", "compiler"]);
          const source = toolset ? decode(toolset.source) : modules.sourceBytes;
          const input = body.stdin ?? "";
          requireInput(typeof input === "string", "Use a framed LSP transcript.");
          const compiler = toolset ? decode(toolset.compiler) : modules.compilerBytes;
          const saved = Object.fromEntries(Object.entries(files).filter(([path]) => /\.watt?$/.test(path)));
          result.output = candidate(modules.runtime, modules.editorBytes, [compiler, input], saved, [], 8, source).output;
          continue;
        }
        if (op === "disk-run" || op === "disk-test") {
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          const root = resolvePath(disk, cwd, name, true);
          requireInput(root || name === "/home", "Select a disk under /home.");
          const selected = args.slice(2, op === "disk-test" ? 4 : 3).map(path => path.replace(/^\/home\//, ""));
          const view = await openMount(disk, root, false, path => selected.includes(path));
          const module = path => {
            const file = path.replace(/^\/home\//, "");
            requireInput(file.endsWith(".wasm") && Object.hasOwn(view.files, file), "Module not found on selected disk.");
            return view.files[file];
          };
          // Only module bytes enter the scalar interpreter. No WASI grant.
          result.output = op === "disk-test"
            ? invoke(modules.runtime, module(args[3]), module(args[2]), "")
            : invoke(modules.runtime, module(args[2]), undefined, args.slice(3));
          result.passed = !/^Error:|^FAIL /m.test(result.output);
          return result;
        }
        if (op === "eval") {
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          result.output = evaluate(modules, name, args[2]);
          const line = JSON.parse(result.output);
          result.passed = name === "doc" ? Array.isArray(line.symbols) : ["type", "value"].includes(line.kind);
          return result;
        }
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
        if (op === "explain") {
          requireInput(!args[5], "Use --mcp-port in a local shell. Studio uses your profile.");
          requireInput(Object.hasOwn(files, pathOf(resolve(name))), "Source file not found.");
        }
        if (op === "bench" || op === "profile" || op === "profile2") {
          if (body.dirty) return { save: true };
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          let report;
          if (op === "profile" || op === "profile2") {
            requireInput(op === "profile2" ? args.length > 10 : [6, 8, 9, 10].includes(args.length),
              "Invalid profile request.");
            const [, program, source, entry, count, format, root, destination, profile, sampling, ...literals] = args;
            requireInput(sampling === undefined || sampling === "" || sampling === "--no-sampling",
              "Invalid profile sampling option.");
            const path = destination ? pathOf(resolve(destination), true) : "";
            requireInput(!destination || path.endsWith(".json"), "Choose a JSON report.");
            const pb = profile ? pathOf(resolve(profile), true) : "";
            requireInput(!profile || pb.endsWith(".pb") || pb.endsWith(".pprof"), "Choose a pprof output.");
            const folder = root ? resolve(root) : "";
            requireInput(!folder || directories.includes(folder), "Directory not found.");
            const input = resolve(source);
            requireInput(!folder || input.endsWith(".wasm") || input.startsWith(folder + "/"), "Source outside profile root.");
            await loadArtifacts(disk, [input, ...(program ? [resolve(program)] : [])]);
            if (!program && !input.endsWith(".wasm")) await loadTools(disk, ["compiler"]);
            const sources = input.endsWith(".wasm") ? {} : await projectSources(disk, modules, [input], folder);
            const { bytes, locations } = input.endsWith(".wasm")
              ? { bytes: binary(input), locations: new Map() }
              : readLocations(modules.measure, compileWith(modules, toolset,
              ["compiler.wasm", "mapped", pathOf(input), "-o", "work.wasm"], sources, ["work.wasm"],
              program ? binary(resolve(program)) : undefined).writes.get("work.wasm"));
            const requested = sampling === "";
            const { sites, instrumented, timing, cpu, ...values } =
              collectCounters(modules, bytes, entry, Number(count), requested, literals);
            for (const site of sites) {
              Object.assign(site, locations.get(site.offset) ?? { file: "", line: 0, column: 0 });
            }
            const instructions = sites.reduce((sum, s) => sum + s.hits, 0);
            const growth_bytes = sites.reduce((sum, s) => sum + (s.growth_pages ?? 0) * 65536, 0);
            async function digest(code) {
              const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", code));
              return Array.from(hash, b => b.toString(16).padStart(2, "0")).join("");
            }
            const wasm_sha256 = await digest(bytes);
            const instrumented_sha256 = await digest(instrumented);
            const { unavailable, rows } = profileDetails(modules.measure, sites, cpu, timing, format !== "json");
            const data = { wasm_sha256, instrumented_sha256, export: entry, ...values, timing, instructions,
              growth_bytes, sites, cpu, unavailable };
            if (pb) {
              const mapped = sites.map(site => ({ ...site,
                file: site.file || "module.wasm" }));
              parents(pb, files, directories);
              artifacts[pb] = encode(encodeProfile(modules.measure, { ...data, sites: mapped }));
              result.download = { path: pb, wasm: artifacts[pb] };
            }
            const json = JSON.stringify(data);
            let output = json;
            if (format !== "json") {
              const summary = values.format
                ? `format=${values.format} signature=${JSON.stringify(values.signature)} args=${JSON.stringify(values.args)} results=${JSON.stringify(values.results)}`
                : `results=[${values.results.join(", ")}]`;
              output = `${measurementLine(entry)} ${summary} instructions=${instructions} growth_bytes=${growth_bytes} timing=${JSON.stringify(timing)}\nCPU sampling ${cpu.samples || (requested ? "unavailable" : "disabled")}\n${rows.map(measurementLine).join("\n")}`;
            }
            // Stage both artifacts in one revision, even if only pprof was requested.
            report = { path, json, output, passed: true };
            if (pb && !path) Object.assign(result, await commit(env.DB, owner, disk));
          } else {
            report = await benchmark(modules, disk, args, resolve, binary);
          }
          if (report.path && report.passed) {
            parents(report.path, files, directories);
            artifacts[report.path] = encode(report.bytes ?? utf8.encode(report.json));
            if (report.bytes) result.download = { path: report.path, wasm: artifacts[report.path] };
            Object.assign(result, await commit(env.DB, owner, disk));
          }
          return { ...result, output: report.output, passed: report.passed };
        }
        if (op === "index") {
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          return { ...result, output: await indexSources(modules, disk, cwd, args) };
        }
        if (op === "library" && args.length > 1) {
          requireInput(!body.dirty || name !== "install", "Save edits before importing files.");
          if (!compute) requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
          await loadTools(disk, ["library"]);
          const { output, writes } = libraryCommand(modules, toolset, ["library.wasm", ...args.slice(1)]);
          result.output = output;
          if (!writes.size) return result;
          const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
          const entries = Array.from(writes, ([path, data]) => [path, decoder.decode(data)]);
          const open = entries.find(([path]) => path.endsWith("/main.watt"))?.[0] ?? entries[0][0];
          const update = await operate(env, owner, "install", { entries, revision }, modules);
          return { ...result, ...update, open, cwd: parent(open) };
        }
        result.intent = args;
        continue;
      }
      if (mode === 0 && args[0] === "tools.wasm") {
        await loadTools(disk, ["tools"]);
        await tools(args);
        continue;
      }
      // A single read-only WATT query can inspect an editor snapshot.
      // Request text only after checking the trusted launch sequence.
      const inspection = calls.length === 1 && mode === 0 && args[0] === "source.wasm" && ["query", "inspect", "inspect2"].includes(args[1]);
      const checkedDoc = args[1] === "inspect2" && args[5] === "doc";
      const query = inspection && !checkedDoc;
      // Resolve the entry and root before asking for editor text or
      // materializing any source. Both expansion modes share this grant.
      let sourceRoot = "", entry;
      if (mode === 0 && args[0] === "source.wasm" &&
          ["inspect", "inspect2", "expand", "staged"].includes(args[1])) {
        sourceRoot = args[3] ? resolvePath(disk, cwd, args[3], true) : "";
        requireInput(!sourceRoot || directories.includes(sourceRoot), "Source directory not found.");
        entry = pathOf(resolvePath(disk, cwd, args[2], true));
        requireInput(!sourceRoot || entry.startsWith(sourceRoot + "/"),
          query ? "Source outside query root." : "Source outside requested root.");
      }
      if (body.dirty && !query) return { save: true };
      if (query && body.dirty && (entry ?? resolve(args[2])) === current && body.stdin === undefined)
        return { buffer: true };
      if (!compute) {
        requireInput(await allowed(env.DB, owner, "compute"), "Compute limit reached.");
        compute = true;
      }
      if (mode === 9 || mode === 10 || mode === 11) {
        await wasi(args, mode);
        continue;
      }
      if (mode === 0 && args[0] === "source.wasm") {
        const named = args[1] === "tool" && args.length === 7;
        const root = named ? resolvePath(disk, cwd, args[6], true) : "";
        requireInput(!named || root, "Select a named disk.");
        const view = named ? await openMount(disk, root, false, () => false) : null;
        const localPath = view
          ? name => resolvePath({ directories: [...view.directories] }, "", name, true)
          : resolve;
        const path = entry ?? pathOf(localPath(args[2]));
        const operand = view ? localPath(args[3]) : undefined;
        if (view) {
          requireInput(operand.endsWith(".wasm") && Object.hasOwn(view.files, operand), "Editor not found.");
          requireInput(Object.hasOwn(view.files, path), "Source not found.");
        }
        args[2] = path;
        await loadTools(disk, ["source"]);
        if (["inspect", "inspect2", "expand", "staged", "patch", "tool"].includes(args[1]))
          await loadTools(disk, ["compiler"]);
        const buffer = query && ((body.dirty && path === current) || (entry && args[4] && body.stdin !== undefined));
        if (!view && !buffer) await loadSources(disk, [path]);
        let stub;
        if (args[1] === "doc" || args[1] === "lint" || checkedDoc) {
          const external = args.indexOf("--external", checkedDoc ? 6 : 3);
          if (external !== -1) {
            stub = pathOf(resolve(args[external + 1]));
            args[external + 1] = stub;
            await loadSources(disk, [stub]);
            if (checkedDoc) requireInput(Object.hasOwn(files, stub), "External documentation not found.");
          }
        }
        // Only a formatter followed by a validation build can write.
        // Direct exec gets a read-only snapshot.
        const outputs = calls.length === 2 && calls[1][0] === 4 ? [path] : [];
        let run;
        try {
          if (args[1] === "patch" || args[1] === "tool") {
            const editing = args[1] === "tool";
            const input = operand ?? localPath(args[3]);
            if (!view) await (editing ? loadArtifacts : loadSources)(disk, [input]);
            // Nested disks supply only source data and the requested editor.
            // Keep the compiler and patch engine pinned to the owner toolset.
            const sources = view ? Object.create(null) : files;
            if (view) {
              for (const name of Object.keys(view.files)) if (/\.watt?$/.test(name)) sources[name] = null;
              sources[path] = sourceDecoder.decode(await readMounted(disk, view, path));
            }
            const request = editing ? "proposal.patch.json" : editablePath(input);
            requireInput(request !== path && Object.hasOwn(sources, path) && (editing || Object.hasOwn(files, request)),
              "Choose a saved source and a separate patch file.");
            let changes = files[request];
            if (editing) {
              const queryBytes = toolset ? decode(toolset.source) : modules.sourceBytes;
              const program = view ? await readMounted(disk, view, input) : binary(input);
              requireInput(input.endsWith(".wasm") && program, "Editor not found.");
              changes = candidate(modules.runtime, program, [queryBytes, path, sources[path]], {}, [], 7, modules.editorBytes).output;
            }
            const plan = ["source.wasm", "patch-plan", path, request];
            if (args[5]) plan.push(args[5]);
            const pair = { [path]: sources[path], [request]: changes };
            const record = tool(modules, toolset, "source", plan, pair, []).output;
            const split = record.indexOf("\n");
            requireInput(split > 0, "Missing patch candidate.");
            const text = JSON.parse(record.slice(0, split));
            validateText(text);
            const { edges, body: prepared } = queryRecord(tool(modules, toolset, "source",
              ["source.wasm", "query-input", path], { [path]: text }, []).output);
            requireInput(!prepared || prepared.startsWith("T"), "Invalid patch expansion.");
            const imports = Object.fromEntries(Object.entries(sources).filter(([key]) => /\.watt?$/.test(key)));
            await prepareImports(imports, path, edges, view);
            compileWith(modules, toolset, ["compiler.wasm", "check", path, "-o", "out.wasm"],
              { ...loaded(imports), [path]: prepared ? prepared.slice(1) : text }, ["out.wasm"]);
            result.output = record.slice(split + 1);
            if (args[4] === "--write") {
              if (view) {
                await publishMounted(root, view, new Map([[path, utf8.encode(text)]]));
              } else {
                files[path] = text;
                result.open = path;
                changed = true;
              }
            }
            continue;
          }
          if (args[1] === "expand" || args[1] === "staged") {
            const format = args[4];
            requireInput(Object.hasOwn(files, path), "Source not found.");
            const record = tool(modules, toolset, "source", args.slice(0, 3), { [path]: files[path] }, []);
            const { edges, body: report } = queryRecord(record.output);
            const { text } = JSON.parse(report);
            validateText(text);
            const imports = Object.fromEntries(Object.entries(files)
              .filter(([key]) => !sourceRoot || key.startsWith(sourceRoot + "/")));
            try {
              await prepareImports(imports, path, edges);
              compileWith(modules, toolset, ["compiler.wasm", "build", path, "-o", "out.wasm"],
                { ...loaded(imports), [path]: text }, ["out.wasm"]);
            } catch (error) {
              const argsWithError = [...args.slice(0, 3), compilerMessage(error)];
              const detail = tool(modules, toolset, "source", argsWithError, { [path]: files[path] }, []);
              throw new DiskError(detail.output);
            }
            result.output = format ? report : text;
            continue;
          }
          if (inspection) {
            // Only queries can use an editor buffer. Documentation reports
            // still require a saved file and receive a read-only snapshot.
            const saved = Object.hasOwn(files, path);
            const input = (query ? body.stdin : undefined) ?? (saved ? files[path] : "");
            validateText(input);
            const sources = body.dirty && path === current ? { [path]: input }
              : saved ? { [path]: files[path] } : {};
            if (args[1] === "inspect" || args[1] === "inspect2") {
              const [, , , , stream, ...flags] = args;
              // Only the JSON format can accompany a record selector.
              // A symbol named "--type" remains an ordinary symbol query.
              const typeIndex = flags[0] === "--type" ? 0
                : flags[0] === "--format" && flags[1] === "json" && flags[2] === "--type" ? 2 : -1;
              const recordName = typeIndex < 0 ? null : flags.splice(typeIndex, 2)[1];
              if (stream) sources[path] = input;
              requireInput(Object.hasOwn(sources, path), "Source not found.");
              // Only the compiler sees expanded code. The second source
              // invocation always uses the original revision and symbols.
              const prepare = saved ? "query-input" : "isolated-input";
              const { edges, body: prepared } = queryRecord(args[1] === "inspect2"
                ? tool(modules, toolset, "source", ["source.wasm", prepare, path], sources, []).output : "");
              let detail = "";
              let verb = saved ? "checked-query" : "isolated-query";
              if (prepared.startsWith("E")) {
                detail = compilerMessage(new Error(prepared.slice(1)));
                verb = "rejected-query";
              } else {
                requireInput(!prepared || prepared.startsWith("T"), "Invalid query preparation record.");
                const code = prepared ? prepared.slice(1) : sources[path];
                try {
                  // A new buffer has no workspace. Older shells pass raw
                  // text, so discover imports with the bundled parser only.
                  let imports = {};
                  if (saved && args[1] === "inspect") {
                    imports = await projectSources(disk, modules, [path], sourceRoot, code);
                  } else if (saved) {
                    imports = Object.fromEntries(Object.keys(files)
                      .filter(key => !sourceRoot || key.startsWith(sourceRoot + "/"))
                      .map(key => [key, null]));
                    await prepareImports(imports, path, edges);
                  }
                  compileWith(modules, toolset, ["compiler.wasm", "check", path, "-o", "out.wasm"],
                    { ...loaded(imports), [path]: code }, ["out.wasm"]);
                } catch (error) {
                  detail = compilerMessage(error);
                  if (prepared) verb = "mapped-query";
                }
              }
              if (stub) sources[stub] = files[stub];
              const report = ["source.wasm", verb, path, detail, ...flags];
              // The shell appends one normalized format after the other options.
              const json = flags.at(-2) === "--format" && flags.at(-1) === "json";
              if (stub && detail && !json) {
                // Preserve both streams and status with the read-only
                // report grant, which carries only the two source inputs.
                const renderer = toolset ? decode(toolset.source) : modules.sourceBytes;
                const { stdout, stderr, status } = candidate(modules.runtime, renderer, report, sources, [], 9);
                requireInput(status === 1, stderr || "Invalid documentation report.");
                return { revision, output: stdout + stderr, passed: false };
              }
              run = tool(modules, toolset, "source", report, sources, []);
              if (recordName !== null) {
                const { revision, file, diagnostics } = JSON.parse(run.output);
                const invalid = diagnostics.some(item => item.code === "INVALID_SOURCE");
                const layout = invalid ? null : JSON.parse(tool(modules, toolset, "compiler",
                  ["compiler.wasm", "record-layout", "input.watt", recordName],
                  { "input.watt": sources[path] }, []).output);
                requireInput(invalid || (layout && typeof layout === "object"), `Unknown record ${recordName}.`);
                run.output = JSON.stringify({ revision, file, diagnostics, type: layout }) + "\n";
              }
            } else {
              run = tool(modules, toolset, "source", args, sources, [], [], input);
            }
          } else {
            const inputs = Object.fromEntries([path, stub]
              .filter(name => name !== undefined && Object.hasOwn(files, name))
              .map(name => [name, files[name]]));
            run = tool(modules, toolset, "source", args, inputs, outputs);
          }
        } catch (error) {
          // A strict report is complete even when warnings fail the command.
          // Wasmi prefixes the guest log with its exit message. Keep the
          // report on the failed, read-only path and discard any writes.
          const start = error.message.search(/\{"(?:revision|diagnostics)":/);
          const checkedReport = args[1] === "inspect2" && ["doc", "lint"].includes(args[5]);
          if (start < 0 || outputs.length || !(checkedReport || args.includes("--strict"))) throw error;
          const output = error.message.slice(start).trim();
          const report = JSON.parse(output);
          if (!Array.isArray(report.diagnostics)) throw error;
          return { revision, output, passed: false };
        }
        result.output = run.output;
        if (run.writes.has(path)) {
          const bytes = run.writes.get(path);
          requireInput(bytes.length <= maxSourceBytes, `Formatted source exceeds ${maxSourceBytes / 1024} KiB.`);
          files[path] = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
          validateText(files[path]);
          result.open = path;
          changed = true;
        }
        continue;
      }
      if (kind === 0) {
        const path = mode & 8 ? resolve(args[0]) : null;
        requireInput(path || args[0] === "compiler.wasm", "Use --compiler FILE.wasm for a local compiler.");
        if (path) requireInput(Object.hasOwn(artifacts, path), "Compiler not found.");
        const temporary = (mode & 4) !== 0;
        const root = rootedCompile(args, temporary) ? resolvePath(disk, cwd, args[6], true) : "";
        requireInput(!root || directories.includes(root), "Directory not found.");
        const roots = [resolve(args[["test", "bench"].includes(args[1]) ? 3 : 2])];
        const suite = args.indexOf("--suite");
        if (suite >= 0) roots.push(resolve(args[suite + 1]));
        Object.assign(compilerInputs, await projectSources(disk, modules, roots, root));
        if (path) await loadArtifacts(disk, [path]);
        else await loadTools(disk, ["compiler"]);
        compiler(args, temporary, path);
      } else {
        const path = resolve(args[0]);
        const inputs = [path];
        if (kind === 2) {
          inputs.push(resolve(args[1]));
          if (args[2]) inputs.push(resolve(args[2]));
        }
        await loadArtifacts(disk, inputs.filter(name => !pending.has(name)));
        if (kind === 2) {
          delete result.download;
          // The trusted shell supplies the exact optional compiler grant.
          // Only the interpreter can request it, before running the suite.
          const measure = () => {
            const candidatePath = args[2] ? resolve(args[2]) : null;
            compiler(args.slice(2), true, candidatePath);
            return binary(resolve(args[6]));
          };
          result.output = invoke(
            modules.runtime, binary(resolve(args[1])), binary(path), "",
            args.length === 3 ? binary(resolve(args[2])) : undefined,
            args.length === 7 ? measure : undefined,
            testOrigin,
          );
          testOrigin = undefined;
        } else {
          const bytes = binary(path);
          // The shell omits an unused compiler flag for an existing module.
          // A real compilation has a separate launch and a temporary output.
          if (mode === 1 && calls.length === 1 && !changed && !pending.size &&
              (args.length === 1 || (args.length === 2 && args[1] === "main"))) {
            const selected = await localMain(localRun, owner, disk, bytes);
            if (selected) return { revision, ...selected };
          }
          result.output = invoke(modules.runtime, bytes, undefined, args.slice(1));
        }
        result.passed = !/^Error:|^FAIL /m.test(result.output);
      }
    }
  } catch (e) {
    throw new DiskError(e.message.slice(0, 600));
  }
  if (changed && result.passed) Object.assign(result, await commit(env.DB, owner, disk));
  return result;
}
