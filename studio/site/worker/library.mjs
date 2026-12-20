// Canonical names double as paths so imports stay relative inside projects.
export function sources(organizations) {
  return organizations.flatMap((org) =>
    org.projects.flatMap((project) =>
      project.files.map(([file, source]) => [org.id + "/" + project.id + "/" + file, source]),
    ),
  );
}
export function search(files, query) {
  const term = query.trim().toLowerCase();
  return files.filter(([path, code]) => path.includes(term) || code.toLowerCase().includes(term));
}
export function group(files, name) {
  const prefix = name.replace(/\/+$/, "");
  if (!prefix.includes("/")) return [];
  return files.filter(([path]) => path === name || path.startsWith(prefix + "/"));
}
export function folders(files) {
  const dirs = new Set();
  for (const [path] of files) {
    const parts = path.split("/");
    for (let i = 2; i < parts.length; i++) dirs.add(parts.slice(0, i).join("/"));
  }
  return [...dirs].sort();
}
