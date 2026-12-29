import { digest } from "./access.mjs";
import { compile, executeWasi, invoke, wasiDiagnostic } from "./wasm.mjs";
import { buildWithOrigin, buildTools, cover } from "./toolset.mjs";
import { parent } from "./paths.mjs";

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
function storedArtifacts(hashes, lengths) {
  const first = new Map();
  const stored = { ...hashes };
  let left = maxRepeatedBytes;
  for (const [path, hash] of Object.entries(hashes)) {
    if (!path.endsWith(".wasm")) continue;
    const original = first.get(hash);
    const length = lengths.get(hash) - 2; // JSON quotes around base64
    if (!original) first.set(hash, path);
    else if (length > original.length + 16 && length <= left) {
      stored[path] = { copyOf: original };
      left -= length;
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

const roles = ["compiler", "source", "shell", "tools", "library"];

export async function loadArtifacts(disk, names) {
  const state = states.get(disk);
  if (!state) return;
  const missing = names.filter(name => disk.artifacts[name] === null);
  const backing = name => "a/" + (state.head.copies?.[name] ?? name);
  await readParts(state, missing.map(backing));
  for (const name of missing) {
    const key = backing(name);
    let bytes = JSON.parse(state.loaded.get(key));
    if (typeof bytes !== "string") {
      const original = "a/" + bytes.copyOf;
      await readParts(state, [original]);
      bytes = JSON.parse(state.loaded.get(original));
    }
    check(typeof bytes === "string", "Invalid stored Wasm copy.");
    disk.artifacts[name] = bytes;
  }
}

export async function loadTools(disk, names) {
  const state = states.get(disk);
  if (!state?.partial || !state.head.profile) return;
  const { head } = state;
  if (head.parts.tools) {
    await readParts(state, ["tools"]);
    disk.toolset ??= JSON.parse(state.loaded.get("tools"));
  } else {
    disk.toolset ??= { ...head.pin };
    const keys = names.map(name => "t/" + name).filter(key => head.parts[key]);
    await readParts(state, keys);
    for (const key of keys) disk.toolset[key.slice(2)] = JSON.parse(state.loaded.get(key));
  }
  if (names.includes("compiler") && disk.toolset.compilerArtifact) {
    const path = disk.toolset.compilerArtifact;
    await loadArtifacts(disk, [path]);
    disk.toolset.compiler = disk.artifacts[path];
  }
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
  await loadArtifacts(disk, [path]);
  return { bytes: disk.artifacts[path] };
}

export async function snapshot(db, owner, selection) {
  const row = await db.prepare("SELECT revision, files FROM disks WHERE owner=?").bind(owner).first();
  if (!row) return { revision: 0, files: { ...initial }, directories: [] };
  let data = JSON.parse(row.files);
  let state;
  if (data.layout === 2) {
    const head = data;
    // A legal disk name can also be a property of Object.prototype.
    if (head.copies) Object.setPrototypeOf(head.copies, null);
    state = { db, owner, head, loaded: new Map(), partial: Array.isArray(selection) };
    const keys = Object.keys(head.parts);
    const files = Object.fromEntries(keys.filter(k => k.startsWith("s/")).map(k => [k.slice(2), null]));
    const artifacts = Object.fromEntries(keys.filter(k => k.startsWith("a/")).map(k => [k.slice(2), null]));
    data = { files, directories: head.directories, artifacts };
    if (head.pin && !state.partial) data.toolset = { ...head.pin };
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
      else if (key.startsWith("t/")) data.toolset[key.slice(2)] = JSON.parse(body);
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

// A committed stamp covers all owner-local changes, including erase and
// recreation. Keep the original token until a legacy manifest is saved.
export async function diskToken(disk) {
  const state = states.get(disk);
  if (state?.head.hashes) return digest(JSON.stringify([state.owner, disk.revision, state.head.stamp]));
  const names = Object.keys(disk.files).sort();
  await loadSources(disk, names);
  return digest(JSON.stringify([disk.revision, names.map(path => [path, disk.files[path]])]));
}

// Plan copy references from owner-local fingerprints. Only a promoted
// alias or detached pinned compiler needs the previous backing bytes.
async function packParts(disk, state, parts, put) {
  const prior = state?.partial ? state.head : null;
  const artifacts = disk.artifacts ?? {};
  const hashes = Object.create(null), copies = Object.create(null);
  const oldKey = name => "a/" + (prior.copies[name] ?? name);
  const lengths = new Map(), payloads = new Map();
  for (const [name, value] of Object.entries(artifacts)) {
    if (value === null) {
      hashes[name] = prior.hashes[name];
      lengths.set(hashes[name], prior.parts[oldKey(name)]);
    } else {
      const hash = hashes[name] = await digest(value);
      lengths.set(hash, size(value));
      payloads.set(hash, value);
    }
  }
  const layout = storedArtifacts(hashes, lengths);
  for (const [name, value] of Object.entries(layout)) {
    const key = "a/" + name;
    if (typeof value !== "string") {
      copies[name] = value.copyOf;
      if (prior?.copies[name] === value.copyOf) parts[key] = prior.parts[key];
      else put(key, JSON.stringify(value), size(value));
    } else if (prior?.hashes[name] === value && !prior.copies[name]) {
      parts[key] = prior.parts[key];
    } else {
      if (!payloads.has(value)) {
        const original = oldKey(name);
        await readParts(state, [original]);
        payloads.set(value, JSON.parse(state.loaded.get(original)));
      }
      put(key, JSON.stringify(payloads.get(value)), lengths.get(value));
    }
  }

  // Keep the capabilities in the manifest and the executable bytes in
  // separate rows. Repoint a compiler alias before removing its backing.
  const pinned = state?.replaceTools ? null : prior;
  const tools = pinned ? pinned.pin : disk.toolset;
  let pin, compilerHash;
  if (tools) {
    pin = { ...tools };
    delete pin.compilerArtifact;
    compilerHash = pinned ? pinned.compilerHash : await digest(tools.compiler);
    const match = Object.keys(hashes).find(name => name.endsWith(".wasm") && hashes[name] === compilerHash);
    if (match) pin.compilerArtifact = match;
    for (const role of roles) {
      const key = "t/" + role;
      delete pin[role];
      if (role === "compiler" && match) continue;
      if (pinned?.parts[key]) parts[key] = pinned.parts[key];
      else if (pinned && role === "compiler") {
        const original = oldKey(tools.compilerArtifact);
        await readParts(state, [original]);
        put(key, state.loaded.get(original), prior.parts[original]);
      } else if (tools[role]) put(key, JSON.stringify(tools[role]), size(tools[role]));
    }
  }

  // Charge exactly the equivalent single-row JSON, including separators.
  let extra = size({ files: {}, directories: [], artifacts: {}, toolset: pin }) - 4;
  let count = 0;
  for (const name of Object.keys(artifacts))
    extra += (count++ ? 1 : 0) + size(name) + 1 + parts["a/" + name];
  for (const role of roles) if (parts["t/" + role])
    extra += size(role) + 2 + parts["t/" + role];
  return { hashes, copies, pin, compilerHash, extra };
}

// D1 batches are transactional. A fresh stamp guards every mutation after
// the compare-and-swap, so even a losing writer at the same revision cannot
// touch the winner's rows. Keep legacy rows intact until the first save.
export async function commit(db, owner, original, preview) {
  const disk = preview ?? original;
  const { revision, directories } = disk;
  const state = states.get(original);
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
  // The original split-row format lacked artifact fingerprints. Upgrade
  // its non-source rows once on save, keeping unloaded sources untouched.
  if (state?.partial && !old.hashes) {
    const prior = await snapshot(db, owner, "project");
    check(states.get(prior)?.head.stamp === old.stamp, stale);
    for (const name of Object.keys(prior.artifacts))
      if (!Object.hasOwn(disk.artifacts, name)) delete prior.artifacts[name];
    for (const [name, value] of Object.entries(disk.artifacts))
      if (value !== null) prior.artifacts[name] = value;
    prior.files = disk.files;
    prior.directories = directories;
    if (state.replaceTools) prior.toolset = disk.toolset;
    const result = await commit(db, owner, prior, preview && prior);
    if (!preview) states.set(original, { ...states.get(prior), partial: true });
    return result;
  }
  const metadata = await packParts(disk, state, parts, put);
  const { extra } = metadata;
  for (const dir of [...directories, ...Object.keys(disk.files)])
    check(!Object.hasOwn(disk.artifacts ?? {}, dir), "An artifact blocks this directory or file.");
  const names = Object.keys(disk.files);
  let bytes = extra + size(directories) + 2 + Math.max(0, names.length - 1);
  for (const path of names) bytes += size(path) + 1 + parts["s/" + path];
  bytes += new TextEncoder().encode(owner).length + 16;
  check(bytes <= maxDiskBytes, `Disk limit exceeded. This revision needs ${bytes} of ${maxDiskBytes} bytes.`);
  if (preview) return;
  const stamp = crypto.randomUUID();
  const profile = metadata.pin && {folder: metadata.pin.folder, revision: metadata.pin.revision};
  const head = JSON.stringify({ layout: 2, stamp, directories, parts, ...metadata, profile });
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
  states.set(disk, { db, owner, head: { ...JSON.parse(head), copies: metadata.copies }, loaded, partial: state?.partial });
  return { revision: revision + 1 };
}

// The guest linker normalizes the entire import before opening a file.
// Canceled path components need no backing directory or storage access.
function compilerPath(file, edge) {
  const parts = edge.split("/");
  if (parts.some(part => !part || /[\x00-\x1f\\:]/.test(part)) ||
      parts.at(-1) === "." || parts.at(-1) === "..") return null;
  let base = parent(file);
  for (const part of parts) {
    if (part === ".") continue;
    if (part === "..") {
      if (!base) return null;
      base = parent(base);
    } else {
      base = base ? base + "/" + part : part;
      if (new TextEncoder().encode(base).length > 512) return null;
    }
  }
  return base;
}

// Resolve imports with the bundled WATT parser, never by matching comments
// or strings. Pin every frontier to the manifest used for the entry.
// An editor buffer may replace the first saved entry for this read only.
export async function projectSources(disk, modules, roots, root = "", buffer) {
  const sources = Object.create(null);
  let pending = roots;
  const buffered = buffer === undefined ? undefined : roots[0];
  const inside = path => !root || path.startsWith(root + "/");
  check(roots.every(inside), "Source outside build root.");
  while (pending.length) {
    const frontier = pending.filter(path => Object.hasOwn(disk.files, path) && !Object.hasOwn(sources, path));
    await loadSources(disk, frontier.filter(path => path !== buffered));
    const next = new Set();
    for (const path of frontier) {
      const text = sources[path] = path === buffered ? buffer : disk.files[path];
      try {
        const { output } = executeWasi(modules.source, ["source.wasm", "dependency-input", path],
          { [path]: text }, "", null, { outputs: [] });
        if (!output.startsWith("D")) continue;
        for (const edge of JSON.parse(output.slice(1, output.indexOf("\n")))) {
          const dependency = compilerPath(path, edge);
          if (dependency && inside(dependency)) next.add(dependency);
        }
      } catch {
        // The compiler provides the authoritative diagnostic for malformed input.
      }
    }
    pending = [...next];
  }
  return sources;
}

// The local host can select a pure call only from an already authorized,
// revision-pinned disk. No stamp, executable or capability comes from JSON.
// Only a declined selection may continue to the existing interpreter.
export function localMain(run, owner, disk, bytes) {
  const state = states.get(disk);
  if (!run || disk.toolset || !state?.head.stamp || state.owner !== owner || bytes.length + 4 > 1048576) return;
  return run(owner, disk.revision, state.head.stamp, bytes);
}

export async function operate(env, owner, name, args, modules, localMcp = false, localRun) {
  const selection = ["read_source", "review", "query", "move_source", "copy_source"].includes(name)
    ? [editablePath(args.path)] : [];
  const disk = await snapshot(env.DB, owner, selection);
  const { revision, files, directories, artifacts = {} } = disk;
  if (name === "set_toolset") {
    check(revision === args.revision, "Disk changed. Reload before switching tools.");
    const state = states.get(disk);
    if (state) state.replaceTools = true;
    if (args.folder === null) delete disk.toolset;
    else {
      const folder = pathOf(args.folder, true);
      try {
        const paths = roles.map(role => folder + "/" + role + ".watt");
        disk.toolset = buildTools(modules, await projectSources(disk, modules, paths), folder, revision);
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
  if (localRun && name === "run") check(args.call !== null, "Invalid entry point.");
  const command = args.call ?? "main";
  check(typeof command === "string" && command.length <= 256, "Invalid entry point.");
  try {
    // A one-shot MCP experiment is compiled from source by the bundled
    // compiler. It cannot change the active toolset or persist a binary.
    const program = args.compiler === undefined ? undefined : pathOf(args.compiler);
    const override = program
      ? compile(modules.compiler, await projectSources(disk, modules, [program]), program) : undefined;
    const external = name === "test" && args.suite !== undefined ? pathOf(args.suite) : undefined;
    if (!program) await loadTools(disk, ["compiler"]);
    const inputs = await projectSources(disk, modules, [path, external].filter(Boolean));
    const { binary, suite, origin } = buildWithOrigin(modules, disk.toolset, inputs, path, name === "test", override, external);
    if (name === "check") return { output: "OK · " + binary.length + " bytes", passed: true };
    if (name === "build")
      return {
        revision,
        path,
        bytes: binary.length,
        wasm: btoa(Array.from(binary, (v) => String.fromCharCode(v)).join("")),
      };
    if (name === "run" && !program && command === "main" && !suite && args.coverage === undefined) {
      const selected = await localMain(localRun, owner, disk, binary);
      if (selected) return { revision, path, ...selected };
    }
    const measure = () => cover(modules, disk.toolset, inputs, path, override);
    const output = invoke(modules.runtime, binary, suite, command, args.coverage ? measure() : undefined, measure, origin);
    return { revision, path, output, passed: !/^Error:|^FAIL /m.test(output) };
  } catch (e) {
    if (localMcp && (name === "check" || name === "build") && args.compiler === undefined && !disk.toolset) {
      // Only the bundled compiler may report a single typed error for this entry.
      const detail = wasiDiagnostic(e, modules.compiler);
      if (detail.length <= 600 && detail.startsWith("TYPE_MISMATCH: " + path + ": compiler: ") &&
          !/[\u0000-\u001f\u007f-\u009f\u2028\u2029]/.test(detail) && / near byte [0-9]+$/.test(detail))
        throw new DiskError(detail);
    }
    const message = e.message.startsWith("compiler:") ? e.message.slice(0, 600) : "Wasm execution failed.";
    throw new DiskError(message);
  }
}
