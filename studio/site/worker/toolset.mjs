// Private toolsets are immutable compiler outputs inside one owner's disk
// revision. Never add user modules to the shared Worker module collection.
import { candidate, compile, executeWasi } from "./wasm.mjs";

export const encode = (bytes) => btoa(Array.from(bytes, (v) => String.fromCharCode(v)).join(""));
export const decode = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

export function buildTools(modules, files, folder, revision) {
  const snapshot = { folder, revision };
  for (const name of ["compiler", "tools", "source", "shell"]) {
    const path = folder + "/" + name + ".watt";
    if (!Object.hasOwn(files, path)) throw Error("Missing " + path + ". Copy WATT toolchain from Library.");
    snapshot[name] = encode(compile(modules.compiler, files, path));
  }
  // Reject broken ABIs before switching. The checks use a synthetic disk,
  // with no owner data, launch grants, settings or network access.
  const input = { "probe.watt": "(module)" };
  build(modules, snapshot, input, "probe.watt");
  tool(modules, snapshot, "tools", ["tools.wasm", "ls"], {}, [], ["probe.watt"]);
  tool(modules, snapshot, "source", ["source.wasm", "fmt", "probe.watt"], input, []);
  dispatch(modules, snapshot, ["watt.wasm"], "help\n");
  return snapshot;
}

export function dispatch(modules, snapshot, args, stdin) {
  const calls = [];
  const { output } = executeWasi(modules.watt, args, {}, stdin, null, {
    launch: (mode, args) => calls.push([mode, args]),
  });
  if (!snapshot) return { output, calls };
  const plan = candidate(modules.runtime, decode(snapshot.shell), args, {}, [], 3, stdin);
  // A modified shell may change its display, but cannot silently substitute
  // a write, an AI request, different arguments or an extra child launch.
  if (JSON.stringify(plan.calls) !== JSON.stringify(calls))
    throw Error("Shell requests differ from trusted CLI.");
  return plan;
}

export function tool(modules, snapshot, name, args, files, outputs, names = []) {
  if (snapshot)
    return candidate(
      modules.runtime,
      decode(snapshot[name]),
      args,
      files,
      outputs,
      name === "tools" ? 1 : 2,
      "",
      names,
    );
  return executeWasi(modules[name], args, files, "", null, { names, outputs });
}

export function compiler(modules, snapshot, args, files, outputs, override) {
  const code = override ?? (snapshot && decode(snapshot.compiler));
  if (code) return candidate(modules.runtime, code, args, files, outputs);
  return executeWasi(modules.compiler, args, files, "", null, { outputs });
}

export function build(modules, snapshot, files, path, test = false, override) {
  const args = ["compiler.wasm", ...(test ? ["test", "--emit-wasm"] : ["build"]), path, "-o", "result.wasm"];
  return compiler(modules, snapshot, args, files, ["result.wasm"], override).writes.get("result.wasm");
}
