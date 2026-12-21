// Canonical storage paths are relative to the single /home mount.
export const parent = (path) => path.slice(0, Math.max(0, path.lastIndexOf("/")));
export const absolute = (path) => (path ? "/home/" + path : "/home");

export function resolvePath(disk, cwd, input, strict = false) {
  if (typeof input !== "string" || !input) throw Error("Enter a path.");
  const parts = input.split("/");
  let base = cwd;
  if (input.startsWith("/")) {
    parts.shift();
    if (parts[0] && parts[0] !== "home") throw Error("Only /home is mounted.");
    parts.shift();
    base = "";
  }
  for (const part of parts) {
    if (base && !disk.directories.includes(base)) throw Error("Directory not found.");
    if (!part || part === ".") continue;
    if (part === "..") {
      if (strict && !base) throw Error("Path escapes /home.");
      base = parent(base);
    } else base = base ? base + "/" + part : part;
  }
  return base;
}

export function directory(disk, cwd, input) {
  const path = resolvePath(disk, cwd, input);
  if (path && !disk.directories.includes(path)) throw Error("Directory not found.");
  return path;
}

export function entries(disk, cwd) {
  const local = (path) => parent(path) === cwd;
  const name = (path) => path.slice(path.lastIndexOf("/") + 1);
  return [
    ...disk.directories
      .filter(local)
      .sort()
      .map((path) => name(path) + "/"),
    ...Object.keys(disk.files).filter(local).sort().map(name),
  ];
}
