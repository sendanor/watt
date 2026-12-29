// Standalone stage/build integrity helpers, copied with the local UI source.
// Hash all regular files; do not follow links or include installed packages.
import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync, readdirSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";

export const sha = bytes => createHash("sha256").update(bytes).digest("hex");
function owned(info) {
  return process.getuid && info.uid === process.getuid() && (info.mode & 0o022) === 0;
}

export function stageFile(path) {
  const before = lstatSync(path);
  if (!before.isFile() || before.isSymbolicLink() || before.nlink !== 1 || !owned(before))
    throw Error("Unsafe local stage file");
  const fd = openSync(path, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const info = fstatSync(fd);
    if (info.dev !== before.dev || info.ino !== before.ino || info.nlink !== 1 || !owned(info))
      throw Error("Local stage file changed");
    const bytes = readFileSync(fd);
    const after = lstatSync(path);
    if (after.dev !== info.dev || after.ino !== info.ino || after.nlink !== 1 || !owned(after))
      throw Error("Local stage file changed");
    return bytes;
  } finally { closeSync(fd); }
}

export function inventory(root, ignored = []) {
  const files = Object.create(null);
  function visit(path, prefix) {
    const info = lstatSync(path);
    if (!info.isDirectory() || info.isSymbolicLink() || !owned(info)) throw Error("Unsafe local stage directory");
    for (const name of readdirSync(path).sort()) {
      if (!prefix && ignored.includes(name)) continue;
      if (!/^[a-zA-Z0-9._-]+$/.test(name) || name === "." || name === "..")
        throw Error("Invalid local stage path");
      const file = join(path, name);
      const relative = prefix + name;
      if (lstatSync(file).isDirectory()) visit(file, relative + "/");
      else {
        const bytes = stageFile(file);
        files[relative] = { size: bytes.length, sha256: sha(bytes) };
      }
    }
  }
  visit(root, "");
  return files;
}

export const stageIgnored = ["dist", "node_modules", "local-stage.json", "local-ui.json"];

export function sameInventory(actual, expected) {
  const names = Object.keys(actual).sort();
  if (!expected || typeof expected !== "object" || Array.isArray(expected) ||
      JSON.stringify(names) !== JSON.stringify(Object.keys(expected).sort())) return false;
  return names.every(name => actual[name].size === expected[name]?.size &&
    actual[name].sha256 === expected[name]?.sha256);
}

export function checkInputs(stage, manifest) {
  if (manifest.version !== 2 || !sameInventory(inventory(stage, stageIgnored), manifest.inputs))
    throw Error("Local stage input inventory or digest mismatch");
}
