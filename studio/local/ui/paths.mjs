// Local state/stages are trusted by the local operator, not protected from
// that operator or root. Disallow symlinks, shared-writable ancestors and
// multiply-linked private files before opening them.
import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync, realpathSync } from "node:fs";
import { dirname, parse, resolve } from "node:path";

function uid() {
  if (!process.getuid) throw Error("Local Studio requires POSIX file ownership");
  return process.getuid();
}

function systemDirectory(path, owner) {
  // The host can map system mount ownership to uid 65534. Limit that
  // exception to conventional root-level system mount anchors.
  return owner === 0 || (owner === 65534 && ["/home", "/tmp", "/var/tmp"].includes(path));
}

export function secureAncestors(path) {
  const resolved = resolve(path);
  const chain = [];
  for (let cursor = resolved;; cursor = dirname(cursor)) {
    chain.unshift(cursor);
    if (cursor === parse(cursor).root) break;
  }
  for (const cursor of chain) {
    const info = lstatSync(cursor);
    const system = systemDirectory(cursor, info.uid);
    const stickyTemp = system && ["/tmp", "/var/tmp"].includes(cursor) && (info.mode & 0o1000) !== 0;
    if (!info.isDirectory() || info.isSymbolicLink() ||
        (info.uid !== uid() && !system) || ((info.mode & 0o022) !== 0 && !stickyTemp))
      throw Error("Local Studio path has an unsafe ancestor");
  }
  return resolved;
}

export function privateDirectory(path) {
  const dir = secureAncestors(path);
  const info = lstatSync(dir);
  if (info.uid !== uid() || (info.mode & 0o077) !== 0 || realpathSync(dir) !== dir)
    throw Error("Local Studio directory must be private and owned by this user");
  return dir;
}

export function privateFile(path) {
  const file = resolve(path);
  secureAncestors(dirname(file));
  const info = lstatSync(file);
  if (!info.isFile() || info.isSymbolicLink() || info.nlink !== 1 ||
      info.uid !== uid() || (info.mode & 0o077) !== 0 || realpathSync(file) !== file)
    throw Error("Local Studio private file must be regular, unlinked and owner-only");
  return { file, info };
}

export function readPrivateFile(path) {
  const { file, info } = privateFile(path);
  const fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const opened = fstatSync(fd);
    if (opened.dev !== info.dev || opened.ino !== info.ino || opened.nlink !== 1)
      throw Error("Local Studio private file changed");
    const bytes = readFileSync(fd);
    const after = privateFile(file).info;
    if (after.dev !== opened.dev || after.ino !== opened.ino)
      throw Error("Local Studio private file changed");
    return bytes;
  } finally { closeSync(fd); }
}
