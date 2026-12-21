// A disposable storage view. Never load a tool or inherit a grant from it.
import { digest, hex } from "./access.mjs";
import { decode } from "./toolset.mjs";

const utf8 = new TextEncoder();
const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const sha = async bytes => new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));

function check(ok) {
  if (!ok) throw Error("Invalid or damaged disk.");
}

// The image format orders paths by unsigned UTF-8 bytes.
function compare(left, right) {
  for (let i = 0; i < Math.min(left.length, right.length); i++) {
    if (left[i] !== right[i]) return left[i] - right[i];
  }
  return left.length - right.length;
}

function valid(name) {
  return !/[:\\\p{Cc}]/u.test(name) && name.split("/").every(p => p && p !== "." && p !== "..");
}

async function unpack(bytes) {
  check(bytes.length >= 45);
  const end = bytes.length - 32;
  const sum = await sha(bytes.subarray(0, end));
  check(compare(sum, bytes.subarray(end)) === 0);
  const view = new DataView(bytes.buffer, bytes.byteOffset, end);
  let cursor = 0;
  function take(n) {
    check(n <= end - cursor);
    cursor += n;
    return bytes.subarray(cursor - n, cursor);
  }
  function count() {
    const n = view.getUint32(cursor, true);
    cursor += 4;
    check(n <= 1024);
    return n;
  }
  check(text.decode(take(9)) === "WATTDISK\x01");
  const files = Object.create(null);
  const directories = new Set();
  const parents = new Set();
  let last = new Uint8Array();
  function entries(directory) {
    for (let i = count(); i; i--) {
      const n = view.getUint16(cursor, true);
      cursor += 2;
      const size = directory ? 0 : view.getUint32(cursor, true);
      if (!directory) cursor += 4;
      const raw = take(n);
      const name = text.decode(raw);
      check(n <= 512 && valid(name) && !Object.hasOwn(files, name));
      for (let j = name.indexOf("/"); j >= 0; j = name.indexOf("/", j + 1)) {
        const parent = name.slice(0, j);
        check(!Object.hasOwn(files, parent));
        parents.add(parent);
      }
      if (directory) {
        check(!directories.has(name));
        directories.add(name);
      } else {
        check(compare(last, raw) < 0 && !parents.has(name));
        last = raw;
        files[name] = take(size);
      }
    }
  }
  entries(false);
  if (cursor < end) {
    check(text.decode(take(4)) === "DIRS");
    entries(true);
  }
  check(cursor === end);
  return { files, revision: hex(await sha(sum)) };
}

export async function readMount(disk, root, op, operand) {
  const artifacts = disk.artifacts ?? {};
  let files, revision;
  if (Object.hasOwn(artifacts, root)) {
    ({ files, revision } = await unpack(decode(artifacts[root])));
  } else {
    const base = root + "/files";
    if (root) {
      const marker = root + "/.watt-disk";
      check(Object.hasOwn(artifacts, marker) && text.decode(decode(artifacts[marker])) === "WATT files 1\n");
      check(disk.directories.includes(base));
    }
    const prefix = root ? base + "/" : "";
    files = Object.create(null);
    for (const [path, value] of Object.entries({ ...disk.files, ...artifacts })) {
      if (path.startsWith(prefix))
        files[path.slice(prefix.length)] = Object.hasOwn(disk.files, path) ? utf8.encode(value) : decode(value);
    }
    // A directory shares the owner's optimistic commit boundary.
    revision = await digest(JSON.stringify([disk.revision, root]));
  }
  if (op === "cat") {
    const path = operand.replace(/^\/home\//, "");
    check(valid(path) && Object.hasOwn(files, path));
    return { args: [op, path], files: { [path]: files[path] }, names: [] };
  }
  const names = Object.keys(files).sort((a, b) => compare(utf8.encode(a), utf8.encode(b)));
  if (op === "list") return { args: operand ? [op, operand] : [op], files: {}, names };
  check(op === "snapshot");
  const sources = names.filter(name => /\.watt?$/.test(name));
  const inputs = Object.fromEntries(sources.map(name => {
    text.decode(files[name]);
    return [name, files[name]];
  }));
  return { args: [op], files: inputs, names: [revision, ...sources] };
}
