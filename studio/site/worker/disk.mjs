import { compile, executeWasi, invoke } from "./wasm.mjs";
import { build, buildTools, cover } from "./toolset.mjs";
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
// Fit the full public catalog while keeping the serialized disk below
// 1 MiB even with 64 KiB of extra artifacts and a 160 KiB toolset.
export const maxDiskBytes = 792 * 1024;
// Leave editing room for the bundled source tool. The workspace and
// request limits still apply independently to the serialized data.
export const maxSourceBytes = 320 * 1024;
export function validateText(source) {
  check(
    typeof source === "string" && !source.includes("\0") && new TextEncoder().encode(source).length <= maxSourceBytes,
    `Use up to ${maxSourceBytes / 1024} KiB of text.`,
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

export async function snapshot(db, owner) {
  const row = await db.prepare("SELECT revision, files FROM disks WHERE owner=?").bind(owner).first();
  if (!row) return { revision: 0, files: { ...initial }, directories: [] };
  // Older rows contain only a path-to-source map. Preserve their implicit
  // directories on the first update, even after deleting the last file.
  const data = JSON.parse(row.files);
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
    return { revision: row.revision, ...data };
  }
  const directories = [];
  for (const path of Object.keys(data)) parents(path, data, directories);
  return { revision: row.revision, files: data, directories };
}

export function encodeDisk({ files, directories, artifacts = {}, toolset }) {
  check(directories.length <= 128, "Disk limit is 128 directories.");
  for (const name of Object.keys(artifacts))
    check(!directories.includes(name) && !Object.hasOwn(files, name), "An artifact blocks this directory or file.");
  // Self-hosting often produces byte-identical compiler artifacts. Store
  // a single local reference for the pinned copy, never a cross-disk link.
  if (toolset) {
    const path = Object.keys(artifacts).find((key) => key.endsWith(".wasm") && artifacts[key] === toolset.compiler);
    if (path) toolset = { ...toolset, compiler: undefined, compilerArtifact: path };
  }
  // Reserve a separate, bounded allowance for compiled private tools.
  // Activating a snapshot must leave the same capacity for user files.
  const encoder = new TextEncoder();
  const workspace = { files, directories, artifacts: storedArtifacts(artifacts) };
  const contents = JSON.stringify(workspace);
  // A bootstrap checkout needs space for its first compiled copy.
  // Reserve 64 KiB for artifacts alone. Keep the source quota intact.
  const bytes = encoder.encode(contents).length;
  const fits = bytes <= maxDiskBytes ||
    (bytes <= maxDiskBytes + 64 * 1024 &&
     encoder.encode(JSON.stringify({ files, directories, artifacts: {} })).length <= maxDiskBytes);
  if (toolset) check(encoder.encode(JSON.stringify(toolset)).length <= 160 * 1024, "Toolset exceeds 160 KiB.");
  const data = toolset ? JSON.stringify({ ...workspace, toolset }) : contents;
  check(
    Object.keys(files).length + Object.keys(artifacts).length <= 128 &&
      fits,
    `Disk limit is 128 files and ${maxDiskBytes / 1024} KiB plus 64 KiB for artifacts.`,
  );
  return data;
}

export async function commit(db, owner, disk) {
  const { revision } = disk;
  const data = encodeDisk(disk);
  const stmt =
    revision === 0
      ? db.prepare("INSERT OR IGNORE INTO disks(owner,revision,files) VALUES(?,1,?)").bind(owner, data)
      : db
          .prepare("UPDATE disks SET files=?, revision=revision+1 WHERE owner=? AND revision=?")
          .bind(data, owner, revision);
  check((await stmt.run()).meta.changes === 1, "Disk changed. Reload before saving.");
  return { revision: revision + 1 };
}

export async function operate(env, owner, name, args, modules) {
  const disk = await snapshot(env.DB, owner);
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
      Array.isArray(args.entries) && args.entries.length > 0 && args.entries.length <= 128,
      "Choose library files.",
    );
    for (const [name, source] of args.entries) {
      const file = pathOf(name);
      check(!Object.hasOwn(files, file) && !directories.includes(file), "Already exists: " + file);
      parents(file, files, directories);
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
    const { binary, suite } = build(modules, disk.toolset, files, path, name === "test", override, external);
    if (name === "check") return { output: "OK · " + binary.length + " bytes", passed: true };
    if (name === "build")
      return {
        revision,
        path,
        bytes: binary.length,
        wasm: btoa(Array.from(binary, (v) => String.fromCharCode(v)).join("")),
      };
    const measure = () => cover(modules, disk.toolset, files, path, override);
    const output = invoke(modules.runtime, binary, suite, command, args.coverage ? measure() : undefined, measure);
    return { revision, path, output, passed: !/^Error:|^FAIL /m.test(output) };
  } catch (e) {
    const message = e.message.startsWith("compiler:") ? e.message.slice(0, 600) : "Wasm execution failed.";
    throw new DiskError(message);
  }
}
