// A disposable storage view. Never load a tool or inherit a grant from it.
import { digest, hex } from "./access.mjs";
import { loadSources, loadArtifacts } from "./disk.mjs";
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
  const tail = bytes.subarray(cursor, end);
  if (cursor < end) {
    check(text.decode(take(4)) === "DIRS");
    entries(true);
  }
  check(cursor === end);
  return { files, directories, parents, tail, revision: hex(await sha(sum)) };
}

export async function openMount(disk, root, folder = false, include = () => true) {
  const artifacts = disk.artifacts ?? {};
  let files, revision, directories, prefix;
  if (!folder && Object.hasOwn(artifacts, root)) {
    await loadArtifacts(disk, [root]);
    return unpack(decode(artifacts[root]));
  } else {
    const base = folder ? root : root + "/files";
    if (root) {
      if (!folder) {
        const marker = root + "/.watt-disk";
        await loadArtifacts(disk, [marker]);
        check(Object.hasOwn(artifacts, marker) && text.decode(decode(artifacts[marker])) === "WATT files 1\n");
      }
      check(disk.directories.includes(base));
    }
    prefix = root ? base + "/" : "";
    directories = new Set(disk.directories.filter(path => path.startsWith(prefix)).map(path => path.slice(prefix.length)));
    const selected = path => path.startsWith(prefix) && include(path.slice(prefix.length));
    await loadSources(disk, Object.keys(disk.files).filter(selected));
    await loadArtifacts(disk, Object.keys(artifacts).filter(selected));
    files = Object.create(null);
    for (const [path, value] of Object.entries({ ...disk.files, ...artifacts })) {
      if (path.startsWith(prefix))
        files[path.slice(prefix.length)] = !selected(path) ? null :
          Object.hasOwn(disk.files, path) ? utf8.encode(value) : decode(value);
    }
    // A directory shares the owner's optimistic commit boundary.
    revision = await digest(JSON.stringify([disk.revision, root]));
  }
  return { files, revision, directories, prefix };
}

// A directory view reserves all names but may defer their payloads. Only
// join a name already in the mount. Images already hold verified bytes.
export async function readMounted(disk, view, name) {
  check(Object.hasOwn(view.files, name));
  if (view.files[name] === null) {
    const path = view.prefix + name;
    if (Object.hasOwn(disk.files, path)) {
      await loadSources(disk, [path]);
      view.files[name] = utf8.encode(disk.files[path]);
    } else {
      await loadArtifacts(disk, [path]);
      view.files[name] = decode(disk.artifacts[path]);
    }
  }
  return view.files[name];
}

// Rewrite only the ordered file table. Preserve empty folders and the
// validated DIRS trailer exactly, including their original byte order.
export async function replaceEntries(view, changes) {
  const { files, directories, parents, tail } = view;
  for (const [path, data] of changes) {
    check(valid(path) && utf8.encode(path).length <= 512 && !directories.has(path) && !parents.has(path));
    for (let i = path.indexOf("/"); i >= 0; i = path.indexOf("/", i + 1)) {
      check(!Object.hasOwn(files, path.slice(0, i)));
      parents.add(path.slice(0, i));
    }
    files[path] = data;
  }
  const rows = Object.entries(files).map(([name, value]) => [utf8.encode(name), value]);
  check(rows.length <= 1024);
  rows.sort(([a], [b]) => compare(a, b));
  const size = rows.reduce((n, [name, value]) => n + 6 + name.length + value.length, 13 + tail.length);
  const bytes = new Uint8Array(size + 32);
  const table = new DataView(bytes.buffer);
  bytes.set(utf8.encode("WATTDISK\x01"));
  table.setUint32(9, rows.length, true);
  let cursor = 13;
  for (const [name, value] of rows) {
    table.setUint16(cursor, name.length, true);
    table.setUint32(cursor + 2, value.length, true);
    bytes.set(name, cursor + 6);
    bytes.set(value, cursor + 6 + name.length);
    cursor += 6 + name.length + value.length;
  }
  bytes.set(tail, cursor);
  bytes.set(await sha(bytes.subarray(0, size)), size);
  return bytes;
}

export async function readMount(disk, root, op, operand) {
  const { files, revision } = await openMount(disk, root, false, name =>
    op === "cat" ? name === operand.replace(/^\/home\//, "") : op === "snapshot" && /\.watt?$/.test(name));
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
