// Local state/stages are trusted by the local operator, not protected from
// that operator or root. Disallow symlinks, shared-writable ancestors and
// multiply-linked private files before opening them.
import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync, realpathSync } from "node:fs";
import { dirname, parse, resolve } from "node:path";

function uid() {
  if (!process.getuid || !process.geteuid || process.getuid() !== process.geteuid())
    throw Error("Local Studio requires an ordinary POSIX user identity");
  return process.geteuid();
}

// A normal host's nobody UID is not trusted. The sole exception is a
// Linux namespace mapping exactly this effective UID to root or itself,
// with no other mapped UIDs. Read the actual kernel overflow UID rather
// than treating a conventional number (65534) as special.
export function namespaceOverflowUid(mapping, overflow, current) {
  const match = /^([0-9]+)[ \t]+([0-9]+)[ \t]+([0-9]+)$/.exec(mapping.trim());
  if (!match || !/^[0-9]+$/.test(overflow.trim())) return null;
  const [inside, outside, count] = match.slice(1).map(Number);
  const mapped = Number(overflow.trim());
  if (![inside, outside, count, mapped].every(n => Number.isSafeInteger(n) && n >= 0 && n < 0xffffffff) ||
      inside !== current || (outside !== 0 && outside !== current) || count !== 1 ||
      mapped === 0 || mapped === current) return null;
  return mapped;
}

function kernelOverflowUid(current) {
  if (process.platform !== "linux") return null;
  try {
    return namespaceOverflowUid(readFileSync("/proc/self/uid_map", "utf8"),
      readFileSync("/proc/sys/kernel/overflowuid", "utf8"), current);
  } catch { return null; }
}

const systemAnchors = new Set(["/home", "/tmp", "/var", "/var/tmp"]);
const temporaryAnchors = new Set(["/tmp", "/var/tmp"]);

// This pure policy is also exercised with normal-host and restricted-
// namespace fixtures. The runtime supplies real lstat/realpath identities
// and actual kernel mapping; never accept an override from a request.
export function validateAncestorEntries(entries, current, overflow) {
  let anchor = null;
  let sawOverflow = false;
  for (const entry of entries) {
    const { path, info, canonical } = entry;
    if (!info.isDirectory() || info.isSymbolicLink() || canonical !== path)
      throw Error("Local Studio path has an unsafe ancestor");
    const mappedSystem = overflow !== null && info.uid === overflow &&
      systemAnchors.has(path) && anchor === null;
    const system = info.uid === 0 || mappedSystem;
    const stickyTemp = system && temporaryAnchors.has(path) && (info.mode & 0o1000) !== 0;
    if ((info.uid !== current && !system) || ((info.mode & 0o022) !== 0 && !stickyTemp))
      throw Error("Local Studio path has an unsafe ancestor");
    if (mappedSystem) sawOverflow = true;
    if (anchor === null && info.uid === current && (info.mode & 0o077) === 0)
      anchor = entry;
  }
  // An unmapped ancestor can only be traversed to reach an actual,
  // canonical, owner-private directory in the restricted namespace.
  if (sawOverflow && anchor === null)
    throw Error("Local Studio path needs a private mapped-user anchor");
  return sawOverflow ? anchor : null;
}

export function secureAncestors(path) {
  const resolved = resolve(path);
  const chain = [];
  for (let cursor = resolved;; cursor = dirname(cursor)) {
    chain.unshift(cursor);
    if (cursor === parse(cursor).root) break;
  }
  const current = uid();
  const entries = chain.map(cursor => {
    const info = lstatSync(cursor);
    if (!info.isDirectory() || info.isSymbolicLink())
      throw Error("Local Studio path has an unsafe ancestor");
    return { path: cursor, info, canonical: realpathSync(cursor) };
  });
  const overflow = entries.some(({ info }) => info.uid !== current && info.uid !== 0)
    ? kernelOverflowUid(current) : null;
  const anchor = validateAncestorEntries(entries, current, overflow);
  if (anchor) {
    const actual = lstatSync(anchor.path);
    if (actual.dev !== anchor.info.dev || actual.ino !== anchor.info.ino ||
        !actual.isDirectory() || actual.isSymbolicLink() || actual.uid !== current ||
        (actual.mode & 0o077) !== 0 || realpathSync(anchor.path) !== anchor.path)
      throw Error("Local Studio mapped-user anchor changed");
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
