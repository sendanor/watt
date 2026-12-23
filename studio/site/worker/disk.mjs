import { compile, executeWasi, invoke } from "./wasm.mjs";
import { build, buildTools, cover } from "./toolset.mjs";
import { parent, resolvePath } from "./paths.mjs";

const initial = {
  "main.watt": `(module
  ;; Square an integer.
  (func $square (export "square") (param $x i32) (result i32)
    (test (args 5) (expect 25))
    (test (args -3) (expect 9))
    (i32.mul (local.get $x) (local.get $x)))

  ;; Run this export without arguments.
  (func $main (export "main") (result i32)
    (call $square (i32.const 12))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
`,
  "add.watt": `(module
  (func $add (export "add") (param $a i32) (param $b i32) (result i32)
    (test (args 4 5) (expect 9))
    (i32.add (local.get $a) (local.get $b))))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
`,
};
export class DiskError extends Error {}
function check(ok, message) {
  if (!ok) throw new DiskError(message);
}
// Retain the legacy encoded quota across normalized D1 rows so
// unused tool or artifact space is available to every other kind of file.
// https://developers.cloudflare.com/d1/platform/limits/
export const maxDiskBytes = 2_000_000;
export const maxSourceBytes = maxDiskBytes;
export function validateText(source) {
  check(
    typeof source === "string" && !source.includes("\0") && new TextEncoder().encode(source).length <= maxSourceBytes,
    `Use text without NUL bytes within the disk limit.`,
  );
}
export function pathOf(path, dir = false) {
  check(
    typeof path === "string" &&
      path.length <= 128 &&
      (dir || /\.watt?$/.test(path)) &&
      path.split("/").every((p) => /^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$/.test(p)),
    dir ? "Use a relative directory path." : "Use a relative .watt or .wat path.",
  );
  return path;
}
// Patch requests are editable text, separate from generated reports.
export function editablePath(path) {
  return pathOf(path, typeof path === "string" && path.endsWith(".patch.json"));
}
export function parents(path, files, directories) {
  for (let p = parent(path); p; p = parent(p)) {
    check(!Object.hasOwn(files, p), "A file blocks this path.");
    if (!directories.includes(p)) directories.push(p);
  }
}
// A fixed-point build produces two identical Wasm files. Within a single
// saved revision, keep one base64 string and direct references to it.
// Bound the total bytes restored by references independently of file count.
const maxRepeatedBytes = 128 * 1024;
function storedArtifacts(artifacts) {
  const first = new Map();
  const stored = { ...artifacts };
  let left = maxRepeatedBytes;
  for (const [path, bytes] of Object.entries(artifacts)) {
    if (!path.endsWith(".wasm")) continue;
    const original = first.get(bytes);
    if (!original) first.set(bytes, path);
    else if (bytes.length > original.length + 16 && bytes.length <= left) {
      stored[path] = { copyOf: original };
      left -= bytes.length;
    }
  }
  return stored;
}

// The manifest is the only mutable head. Each read of a payload checks
// the same owner and head inside the SQL statement, including after erase
// and recreation at revision one. No transaction spans a guest invocation.
const states = new WeakMap();
const size = value => new TextEncoder().encode(JSON.stringify(value)).length;
const stale = "Disk changed. Reload before saving.";

async function readParts(state, paths) {
  const { db, owner, head, loaded } = state;
  const keys = [...new Set(paths)].filter(key => Object.hasOwn(head.parts, key) && !loaded.has(key));
  if (!keys.length) return;
  const rows = await db.prepare(
    "SELECT path, body FROM disk_parts WHERE owner=? AND path IN (SELECT value FROM json_each(?)) " +
    "AND EXISTS (SELECT 1 FROM disks WHERE owner=? AND json_extract(files,'$.stamp')=?)",
  ).bind(owner, JSON.stringify(keys), owner, head.stamp).all();
  check(rows.results.length === keys.length, stale);
  for (const { path, body } of rows.results) loaded.set(path, body);
}

// Null entries represent unloaded sources. Only explicitly selected names
// are handed to the synchronous guest. Empty text is a real loaded value.
export async function loadSources(disk, names) {
  const state = states.get(disk);
  if (!state) return;
  const missing = names.filter(name => disk.files[name] === null);
  await readParts(state, missing.map(name => "s/" + name));
  for (const name of missing) disk.files[name] = state.loaded.get("s/" + name);
}

// A browser refresh needs names, the selected editor buffer and a public
// toolset label. A download fetches one owner-local artifact, including at
// most one copy reference, without returning any pinned tool bytes.
export async function workspace(db, owner, focus) {
  const disk = await snapshot(db, owner, []);
  const state = states.get(disk);
  if (!state) return disk;
  const path = Object.hasOwn(disk.files, focus) ? focus : Object.keys(disk.files)[0];
  if (path) await loadSources(disk, [path]);
  return { ...disk, toolset: state.head.profile };
}

export async function download(db, owner, { path, revision }) {
  const disk = await snapshot(db, owner, []);
  check(revision === disk.revision && Object.hasOwn(disk.artifacts ?? {}, path), "Artifact unavailable.");
  const state = states.get(disk);
  if (!state) return { bytes: disk.artifacts[path] };
  const read = async key => {
    await readParts(state, [key]);
    return JSON.parse(state.loaded.get(key));
  };
  const value = await read("a/" + path);
  const bytes = typeof value === "string" ? value : await read("a/" + value.copyOf);
  check(typeof bytes === "string", "Invalid stored Wasm copy.");
  return { bytes };
}

export async function snapshot(db, owner, selection) {
  const row = await db.prepare("SELECT revision, files FROM disks WHERE owner=?").bind(owner).first();
  if (!row) return { revision: 0, files: { ...initial }, directories: [] };
  let data = JSON.parse(row.files);
  let state;
  if (data.layout === 2) {
    const head = data;
    if (typeof selection === "function") selection = selection(head);
    state = { db, owner, head, loaded: new Map(), partial: Array.isArray(selection) };
    const keys = Object.keys(head.parts);
    const files = Object.fromEntries(keys.filter(k => k.startsWith("s/")).map(k => [k.slice(2), null]));
    const artifacts = Object.fromEntries(keys.filter(k => k.startsWith("a/")).map(k => [k.slice(2), null]));
    data = { files, directories: head.directories, artifacts };
    if (state.partial) {
      const disk = { revision: row.revision, ...data };
      states.set(disk, state);
      await loadSources(disk, selection);
      return disk;
    }
    await readParts(state, selection === "project" ? keys.filter(k => !k.startsWith("s/")) : keys);
    for (const [key, body] of state.loaded) {
      if (key.startsWith("s/")) files[key.slice(2)] = body;
      else if (key.startsWith("a/")) artifacts[key.slice(2)] = JSON.parse(body);
      else data.toolset = JSON.parse(body);
    }
  }
  if (Array.isArray(data.directories)) {
    // Expand against the original values before any mutation. A missing
    // file or a reference to another reference is never followed.
    let left = maxRepeatedBytes;
    const stored = data.artifacts ?? {};
    const expanded = { ...stored };
    for (const [path, item] of Object.entries(stored)) {
      if (typeof item === "string") continue;
      const bytes = stored[item?.copyOf];
      check(
        path.endsWith(".wasm") && Object.hasOwn(stored, item?.copyOf) &&
          typeof bytes === "string" && bytes.length <= left,
        "Invalid stored Wasm copy.",
      );
      expanded[path] = bytes;
      left -= bytes.length;
    }
    if (data.artifacts) data.artifacts = expanded;
    // Resolve only within this owner's row, before any edit. Replacing or
    // deleting the original artifact cannot change the active compiler.
    const path = data.toolset?.compilerArtifact;
    if (path) {
      check(Object.hasOwn(data.artifacts, path), "Missing pinned compiler.");
      data.toolset.compiler = data.artifacts[path];
      delete data.toolset.compilerArtifact;
    }
    const disk = { revision: row.revision, ...data };
    if (state) states.set(disk, state);
    return disk;
  }
  const directories = [];
  for (const path of Object.keys(data)) parents(path, data, directories);
  return { revision: row.revision, files: data, directories };
}

export function encodeDisk({ files, directories, artifacts = {}, toolset }, owner = "") {
  const dirs = new Set(directories);
  for (const name of Object.keys(artifacts))
    check(!dirs.has(name) && !Object.hasOwn(files, name), "An artifact blocks this directory or file.");
  // Self-hosting often produces byte-identical compiler artifacts. Store
  // a single local reference for the pinned copy, never a cross-disk link.
  if (toolset) {
    const path = Object.keys(artifacts).find((key) => key.endsWith(".wasm") && artifacts[key] === toolset.compiler);
    if (path) toolset = { ...toolset, compiler: undefined, compilerArtifact: path };
  }
  const data = JSON.stringify({ files, directories, artifacts: storedArtifacts(artifacts), toolset });
  const encoder = new TextEncoder();
  // SQLite record header plus an eight-byte revision. The owner and
  // workspace are UTF-8 strings and both count against the same row.
  const bytes = encoder.encode(data).length + encoder.encode(owner).length + 16;
  check(bytes <= maxDiskBytes, `Disk limit exceeded. This revision needs ${bytes} of ${maxDiskBytes} bytes.`);
  return data;
}

// D1 batches are transactional. A fresh stamp guards every mutation after
// the compare-and-swap, so even a losing writer at the same revision cannot
// touch the winner's rows. Keep legacy rows intact until the first save.
export async function commit(db, owner, disk) {
  const { revision, directories } = disk;
  const state = states.get(disk);
  check(!state || (state.db === db && state.owner === owner), stale);
  // A complete replacement may come from a caller with only a numeric
  // revision. Pin its current manifest before constructing the batch.
  const current = revision && !state
    ? await db.prepare("SELECT files FROM disks WHERE owner=? AND revision=?").bind(owner, revision).first()
    : null;
  const old = state?.head ?? (current && JSON.parse(current.files));
  const parts = Object.create(null);
  const changed = Object.create(null);
  function put(key, body, bytes) {
    parts[key] = bytes;
    if (state?.loaded.get(key) !== body) changed[key] = body;
  }
  for (const [name, text] of Object.entries(disk.files)) {
    const key = "s/" + name;
    if (text === null) parts[key] = old.parts[key];
    else put(key, text, size(text));
  }
  // Most shell builds append a fresh output. Only replacements and
  // possible equal-size copies need the existing artifact reference graph.
  const outputs = state?.partial
    ? Object.entries(disk.artifacts).filter(([, value]) => value !== null) : [];
  if (outputs.length) {
    const sizes = new Set(Object.keys(old.parts).filter(k => k.startsWith("a/")).map(k => old.parts[k]));
    if (outputs.some(([path, value]) => Object.hasOwn(old.parts, "a/" + path) || sizes.has(size(value)))) {
      const prior = await snapshot(db, owner, "project");
      check(states.get(prior)?.head.stamp === old.stamp, stale);
      Object.assign(prior.artifacts, Object.fromEntries(outputs));
      prior.files = disk.files;
      prior.directories = directories;
      return commit(db, owner, prior);
    }
  }
  // Source-only edits keep the previous serialized toolset and artifacts.
  // Compute the exact original quota charge without fetching their bytes.
  let extra;
  if (state?.partial) {
    for (const key of Object.keys(old.parts)) if (!key.startsWith("s/")) parts[key] = old.parts[key];
    extra = old.extra;
    let count = Object.keys(disk.artifacts).length - outputs.length;
    for (const [path, value] of outputs) {
      const bytes = size(value);
      put("a/" + path, JSON.stringify(value), bytes);
      extra += (count++ ? 1 : 0) + size(path) + 1 + bytes;
    }
  } else {
    const packed = JSON.parse(encodeDisk(disk, owner));
    for (const [name, value] of Object.entries(packed.artifacts)) {
      put("a/" + name, JSON.stringify(value), size(value));
    }
    if (packed.toolset) put("tools", JSON.stringify(packed.toolset), size(packed.toolset));
    extra = size(packed) - size(packed.files) - size(directories);
  }
  for (const dir of [...directories, ...Object.keys(disk.files)])
    check(!Object.hasOwn(disk.artifacts ?? {}, dir), "An artifact blocks this directory or file.");
  const names = Object.keys(disk.files);
  let bytes = extra + size(directories) + 2 + Math.max(0, names.length - 1);
  for (const path of names) bytes += size(path) + 1 + parts["s/" + path];
  bytes += new TextEncoder().encode(owner).length + 16;
  check(bytes <= maxDiskBytes, `Disk limit exceeded. This revision needs ${bytes} of ${maxDiskBytes} bytes.`);
  const stamp = crypto.randomUUID();
  const profile = state?.partial ? old.profile : disk.toolset && {folder: disk.toolset.folder, revision: disk.toolset.revision};
  const head = JSON.stringify({ layout: 2, stamp, directories, parts, extra, profile });
  const update = revision === 0
    ? db.prepare("INSERT OR IGNORE INTO disks(owner,revision,files) VALUES(?,1,?)").bind(owner, head)
    : db.prepare("UPDATE disks SET files=?, revision=revision+1 WHERE owner=? AND revision=? AND json_extract(files,'$.stamp') IS ?")
        .bind(head, owner, revision, old?.stamp ?? null);
  const guard = "EXISTS (SELECT 1 FROM disks WHERE owner=? AND json_extract(files,'$.stamp')=?)";
  const removed = Object.keys(old?.parts ?? {}).filter(key => !Object.hasOwn(parts, key));
  const result = await db.batch([
    update,
    db.prepare("DELETE FROM disk_parts WHERE owner=? AND " + guard +
      " AND path IN (SELECT value FROM json_each(?))").bind(owner, owner, stamp, JSON.stringify(removed)),
    db.prepare("INSERT OR REPLACE INTO disk_parts(owner,path,body) SELECT ?,key,value FROM json_each(?) WHERE " + guard)
      .bind(owner, JSON.stringify(changed), owner, stamp),
  ]);
  check(result[0].meta.changes === 1, stale);
  const loaded = new Map(state?.loaded);
  for (const key of removed) loaded.delete(key);
  for (const [key, body] of Object.entries(changed)) loaded.set(key, body);
  states.set(disk, { db, owner, head: JSON.parse(head), loaded, partial: state?.partial });
  return { revision: revision + 1 };
}

// Resolve imports with the bundled WATT parser, never by matching comments
// or strings. Pin every frontier to the manifest used for the entry.
export async function projectSources(disk, modules, roots) {
  const sources = Object.create(null);
  let pending = roots;
  while (pending.length) {
    await loadSources(disk, pending);
    const next = new Set();
    for (const path of pending) {
      if (!Object.hasOwn(disk.files, path) || Object.hasOwn(sources, path)) continue;
      const text = sources[path] = disk.files[path];
      try {
        const { output } = executeWasi(modules.source, ["source.wasm", "dependency-input", path],
          { [path]: text }, "", null, { outputs: [] });
        if (!output.startsWith("D")) continue;
        for (const edge of JSON.parse(output.slice(1, output.indexOf("\n")))) {
          if (!edge.startsWith("/")) next.add(resolvePath(disk, parent(path), edge, true));
        }
      } catch {
        // The compiler provides the authoritative diagnostic for malformed input.
      }
    }
    pending = [...next];
  }
  return sources;
}

export async function operate(env, owner, name, args, modules) {
  const project = ["build", "check", "test", "run"].includes(name) && args.compiler === undefined;
  const selection = name === "delete_source" ? head => Object.hasOwn(head.parts, "a/" + args.path) ? "project" : []
    : ["list_files", "write_source", "mkdir", "rmdir", "install"].includes(name) ? []
    : ["read_source", "review", "query", "move_source", "copy_source"].includes(name) ? [editablePath(args.path)]
    : project ? head => head.parts.tools ? undefined : [] : undefined;
  const disk = await snapshot(env.DB, owner, selection);
  const { revision, files, directories, artifacts = {} } = disk;
  if (name === "set_toolset") {
    check(revision === args.revision, "Disk changed. Reload before switching tools.");
    if (args.folder === null) delete disk.toolset;
    else {
      const folder = pathOf(args.folder, true);
      try {
        disk.toolset = buildTools(modules, files, folder, revision);
      } catch (e) {
        throw new DiskError(e.message.slice(0, 600));
      }
    }
    return commit(env.DB, owner, disk);
  }
  if (name === "list_files")
    return { revision, paths: Object.keys(files).sort(), directories: directories.sort() };
  if (name === "mkdir" || name === "rmdir") {
    check(revision === args.revision, "Disk changed. Reload before saving.");
    const path = pathOf(args.path, true);
    if (name === "mkdir") {
      check(
        !directories.includes(path) && !Object.hasOwn(artifacts, path) && !Object.hasOwn(files, path),
        "Path already exists.",
      );
      check(!parent(path) || directories.includes(parent(path)), "Parent directory not found.");
      directories.push(path);
    } else {
      check(directories.includes(path), "Directory not found.");
      check(
        ![...directories, ...Object.keys(files), ...Object.keys(artifacts)].some(
          (child) => parent(child) === path,
        ),
        "Directory is not empty.",
      );
      directories.splice(directories.indexOf(path), 1);
    }
    return commit(env.DB, owner, disk);
  }
  if (name === "install") {
    check(revision === args.revision, "Disk changed. Reload before installing.");
    check(
      Array.isArray(args.entries) && args.entries.length > 0,
      "Choose library files.",
    );
    // Bound generated parent paths during expansion. A short list of
    // deeply nested names can otherwise exceed the row before encoding.
    const dirs = new Set(directories);
    let remaining = maxDiskBytes;
    for (const [name, source] of args.entries) {
      const file = pathOf(name);
      check(!Object.hasOwn(files, file) && !dirs.has(file), "Already exists: " + file);
      for (let dir = parent(file); dir; dir = parent(dir)) {
        check(!Object.hasOwn(files, dir), "A file blocks this path.");
        if (dirs.has(dir)) break;
        remaining -= dir.length + 3;
        check(remaining >= 0, "Disk limit exceeded.");
        dirs.add(dir);
        directories.push(dir);
      }
      validateText(source);
      files[file] = source;
    }
    return commit(env.DB, owner, disk);
  }
  if (name === "delete_source" && Object.hasOwn(artifacts, args.path)) {
    check(revision === args.revision, "Disk changed. Reload before deleting.");
    delete artifacts[args.path];
    return commit(env.DB, owner, disk);
  }
  const path = editablePath(args.path);
  const exists = Object.hasOwn(files, path);
  if (["write_source", "delete_source", "move_source", "copy_source"].includes(name)) {
    check(revision === args.revision, "Disk changed. Reload before saving.");
    if (name === "write_source") {
      check(!directories.includes(path) && !Object.hasOwn(artifacts, path), "This path is a directory or artifact.");
      parents(path, files, directories);
      validateText(args.source);
      files[path] = args.source;
    } else {
      check(exists, "File not found.");
      if (name !== "delete_source") {
        const to = editablePath(args.to);
        check(!Object.hasOwn(files, to) && !Object.hasOwn(artifacts, to) && !directories.includes(to), "Destination exists.");
        parents(to, files, directories);
        files[to] = files[path];
      }
      if (name !== "copy_source") delete files[path];
    }
    return commit(env.DB, owner, disk);
  }
  check(exists, "File not found.");
  if (name === "read_source") return { revision, path, source: files[path] };
  pathOf(path);
  if (name === "review" || name === "query") {
    // A read-only agent may inspect a single source, never execute a
    // profile tool or expose the remaining disk to a replacement module.
    const argv = ["source.wasm", name, path];
    for (const option of ["symbol", "select"]) {
      const value = args[option];
      if (value === undefined) continue;
      check(
        name === "query" && typeof value === "string" && value.isWellFormed() &&
          !value.includes("\0") && new TextEncoder().encode(value).length <= 3500,
        "Invalid query argument.",
      );
      argv.push("--" + option, value);
    }
    try {
      const { output } = executeWasi(modules.source, argv, { [path]: files[path] }, "", null, { outputs: [] });
      return { revision, path, report: JSON.parse(output) };
    } catch {
      throw new DiskError("Cannot inspect source. Check the syntax and selector.");
    }
  }
  check(["build", "check", "test", "run"].includes(name), "Unknown operation.");
  if (args.revision !== undefined) check(revision === args.revision, "Disk changed. Reload before running.");
  check(args.coverage === undefined || (name === "test" && typeof args.coverage === "boolean"), "Invalid coverage request.");
  const command = args.call ?? "main";
  check(typeof command === "string" && command.length <= 256, "Invalid entry point.");
  try {
    // A one-shot MCP experiment is compiled from source by the bundled
    // compiler. It cannot change the active toolset or persist a binary.
    const override =
      args.compiler === undefined ? undefined : compile(modules.compiler, files, pathOf(args.compiler));
    const external = name === "test" && args.suite !== undefined ? pathOf(args.suite) : undefined;
    const inputs = project && !disk.toolset ? await projectSources(disk, modules, [path, external].filter(Boolean)) : files;
    const { binary, suite } = build(modules, disk.toolset, inputs, path, name === "test", override, external);
    if (name === "check") return { output: "OK · " + binary.length + " bytes", passed: true };
    if (name === "build")
      return {
        revision,
        path,
        bytes: binary.length,
        wasm: btoa(Array.from(binary, (v) => String.fromCharCode(v)).join("")),
      };
    const measure = () => cover(modules, disk.toolset, inputs, path, override);
    const output = invoke(modules.runtime, binary, suite, command, args.coverage ? measure() : undefined, measure);
    return { revision, path, output, passed: !/^Error:|^FAIL /m.test(output) };
  } catch (e) {
    const message = e.message.startsWith("compiler:") ? e.message.slice(0, 600) : "Wasm execution failed.";
    throw new DiskError(message);
  }
}
