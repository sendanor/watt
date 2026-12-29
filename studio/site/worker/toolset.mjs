// Private toolsets are immutable compiler outputs inside one owner's disk
// revision. Never add user modules to the shared Worker module collection.
import { sources } from "./library.mjs";
import { candidate, compile, executeWasi, pinnedLibrary } from "./wasm.mjs";

export const encode = (bytes) => btoa(Array.from(bytes, (v) => String.fromCharCode(v)).join(""));
export const decode = (text) => Uint8Array.from(atob(text), (c) => c.charCodeAt(0));

export function buildTools(modules, files, folder, revision) {
  const snapshot = { folder, revision, paired: true, policy: true, repl: true, inspect: true, quoted: true, index: true, explain: true, turns: true, bench: true, measure: true, comparison: true, sampling: true, profile2: true, lowering: true };
  for (const name of ["compiler", "tools", "source", "shell"]) {
    const path = folder + "/" + name + ".watt";
    if (!Object.hasOwn(files, path)) throw Error("Missing " + path + ". Copy WATT toolchain from Library.");
    snapshot[name] = encode(compile(modules.compiler, files, path));
  }
  // Profiles created before the catalog guest keep the bundled reader.
  const path = folder + "/library.watt";
  if (Object.hasOwn(files, path)) {
    snapshot.library = encode(compile(modules.compiler, files, path));
    libraryCommand(modules, snapshot, ["library.wasm", "orgs"]);
  }
  // Reject broken ABIs before switching. The checks use a synthetic disk,
  // with no owner data, launch grants, settings or network access.
  const input = { "probe.watt": '(module (func (export "f") (result i32) (test (args) (expect 1)) i32.const 1))' };
  build(modules, snapshot, input, "probe.watt");
  build(modules, snapshot, input, "probe.watt", true);
  tool(modules, snapshot, "tools", ["tools.wasm", "ls"], {}, [], ["probe.watt"]);
  tool(modules, snapshot, "source", ["source.wasm", "fmt", "probe.watt"], input, []);
  dispatch(modules, snapshot, ["watt.wasm"], "help\n");
  dispatch(modules, snapshot, ["watt.wasm"], "test probe.watt\n");
  return snapshot;
}

// Profiles pinned before paired emission issued a build, then a suite
// extraction. Derive both grants from the trusted plan. Never accept a
// different filename, mode, invocation order or additional launch.
function legacyCalls(calls) {
  if (calls.length !== 2 || (calls[1][0] & 3) !== 2 || calls[0][1][6] !== "--module") return calls;
  const [mode, args] = calls[0];
  const [program, , , source, , , , out] = args;
  return [
    [mode, [program, "build", source, "-o", out]],
    [mode, [...args.slice(0, 6), ...args.slice(8)]],
    calls[1],
  ];
}

export function dispatch(modules, snapshot, args, stdin) {
  const calls = [];
  const { output } = executeWasi(modules.watt, args, {}, stdin, null, {
    launch: (mode, args) => calls.push([mode, args]),
  });
  // Older profiles only sent a UI intent for expressions. Use the complete
  // bundled plan for them, never the older shell's unverified arguments.
  const [mode, request] = calls[0] ?? [];
  if (!snapshot || (!snapshot.bench && (mode & 3) === 0 && request?.[1] === "bench") || (mode === 3 && (
    (!snapshot.sampling && request[0] === "profile") ||
    // A pin that predates --arg cannot authorize a shortened request.
    (!snapshot.profile2 && request[0] === "profile2") ||
    (!snapshot.comparison && request[0] === "bench") ||
    (!snapshot.turns && ["generate", "optimize"].includes(request[0])) ||
    (!snapshot.explain && request[0] === "explain") ||
    (!snapshot.index && request[0] === "index") ||
    (!snapshot.repl && ["eval", "repl"].includes(request[0])) ||
    // Older numeric wrappers did not terminate trailing comments.
    (request[0] === "eval" && (request[1] === "doc" ? !snapshot.inspect : !snapshot.quoted))
  )))
    return { output, calls };
  const plan = candidate(modules.runtime, decode(snapshot.shell), args, {}, [], 3, stdin);
  // A modified shell may change its display, but cannot silently substitute
  // a write, an AI request, different arguments or an extra child launch.
  // Older shells lacked the conditional coverage grant and used build
  // for disposable targets. Only remove authority from the trusted plan.
  const grants = snapshot.policy ? calls : calls.map(([mode, argv]) => {
    if ((mode & 3) === 2 && argv.length === 7) return [mode, argv.slice(0, 2)];
    if ((mode === 4 || mode === 12) && argv[1] === "target") return [mode, [argv[0], "build", ...argv.slice(2)]];
    return [mode, argv];
  });
  // Pinned pre-expansion shells used the same read-only grant with
  // a different verb. Keep the exact path, root, stream and option list.
  if (!snapshot.lowering && mode === 0 && calls.length === 1 &&
      request[0] === "source.wasm" && request[1] === "inspect2" && plan.calls[0]?.[1][1] === "inspect")
    request[1] = "inspect";
  // Keep the previous read-only build and render pair for an older pinned
  // external text reporter. Its compiler output stays in the scratch view.
  if (mode === 0 && calls.length === 1 && request[0] === "source.wasm" &&
      request[1] === "inspect2" && request[5] === "doc" && request.includes("--external", 6) &&
      !(request.at(-2) === "--format" && request.at(-1) === "json")) {
    const [, , path, root, , , ...flags] = request;
    const compileArgs = ["compiler.wasm", "build", path, "-o", "out.wasm", ...(root ? ["--root", root] : [])];
    const previous = [[4, compileArgs], [0, ["source.wasm", "doc", path, ...flags]]];
    if (JSON.stringify(plan.calls) === JSON.stringify(previous)) return plan;
  }
  const expected = snapshot.paired ? grants : legacyCalls(grants);
  const observed = JSON.stringify(plan.calls);
  if (observed === JSON.stringify(expected)) return plan;
  // Older pinned shells used build for source validation. Compare every
  // launch with the former scratch plan and execute the trusted checks.
  const former = expected.map(([mode, argv]) =>
    (mode === 4 || mode === 12) && argv[1] === "check"
      ? [mode, [argv[0], "build", ...argv.slice(2)]] : [mode, argv]);
  if (observed === JSON.stringify(former)) return { ...plan, calls: expected };
  throw Error("Shell requests differ from trusted CLI. Check your shell version or restore bundled tools.");
}

export function tool(modules, snapshot, name, args, files, outputs, names = [], stdin = "") {
  if (snapshot)
    return candidate(
      modules.runtime,
      decode(snapshot[name]),
      args,
      files,
      outputs,
      name === "tools" ? 1 : 2,
      stdin,
      names,
    );
  return executeWasi(modules[name], args, files, stdin, null, { names, outputs });
}

export function compiler(modules, snapshot, args, files, outputs, override, inspect = false) {
  const pinned = snapshot && (args[1] !== "bench" || snapshot.bench);
  const code = override ?? (pinned && decode(snapshot.compiler));
  const result = code
    ? candidate(modules.runtime, code, args, files, outputs, inspect ? 10 : 0)
    : executeWasi(modules.compiler, args, files, "", null, { outputs });
  // The host knows which compiler actually ran. Keep the receipt on this
  // invocation, never on a disk, a path or a user-controlled module.
  const paired = args[1] === "test" && args[2] === "--emit-wasm" &&
    args[4] === "-o" && args[6] === "--module";
  if (!paired && args[1] !== "target") return result;
  if (code && (code.length !== modules.compilerBytes?.length ||
      !code.every((value, i) => value === modules.compilerBytes[i]))) return result;
  const origin = paired
    ? { binary: result.writes.get(args[7]), suite: result.writes.get(args[5]) }
    : { target: result.writes.get(args[4]) };
  return { ...result, origin };
}

export function cover(modules, snapshot, files, path, override) {
  const args = ["compiler.wasm", "cover", path, "-o", "cov.wasm"];
  return compiler(modules, snapshot, args, files, ["cov.wasm"], override).writes.get("cov.wasm");
}

export function build(...args) {
  const { binary, suite } = buildWithOrigin(...args);
  return { binary, suite };
}

export function buildWithOrigin(modules, snapshot, files, path, test = false, override, external) {
  if (test && snapshot && !snapshot.paired && !override && !external) {
    const { binary } = build(modules, snapshot, files, path);
    const args = ["compiler.wasm", "test", "--emit-wasm", path, "-o", "tests.wasm"];
    const { writes } = compiler(modules, snapshot, args, files, ["tests.wasm"]);
    return { binary, suite: writes.get("tests.wasm") };
  }
  const args = test
    ? ["compiler.wasm", "test", "--emit-wasm", path, "-o", "tests.wasm", "--module", "result.wasm"]
    : ["compiler.wasm", "build", path, "-o", "result.wasm"];
  if (external) args.push("--suite", external);
  const outputs = test ? ["tests.wasm", "result.wasm"] : ["result.wasm"];
  const { writes, origin } = compiler(modules, snapshot, args, files, outputs, override);
  return { binary: writes.get("result.wasm"), suite: writes.get("tests.wasm"), origin };
}

// Neither reader receives private files. The reviewed guest authorizes an
// exact set of new paths. A custom build may change its display but cannot
// silently substitute code for the published sources.
export function libraryCommand(modules, snapshot, args) {
  const { catalog } = modules;
  const catalogBytes = new TextEncoder().encode(catalog);
  if (catalogBytes.length > (4 << 20)) throw Error("Library catalog exceeds 4 MiB");
  const outputs = args[1] === "install" ? sources(JSON.parse(catalog)).map(([path]) => path) : [];
  const trusted = executeWasi(modules.library, args, {}, catalogBytes, null, { outputs, exclusive: true });
  if (!snapshot?.library) return trusted;
  const paths = [...trusted.writes.keys()];
  const run = pinnedLibrary(modules.runtime, decode(snapshot.library), args, paths, catalogBytes);
  if (!run) return trusted;
  for (const [path, bytes] of run.writes) {
    const expected = trusted.writes.get(path);
    if (bytes.length !== expected.length || bytes.some((b, i) => b !== expected[i]))
      throw Error("Library sources differ from the published catalog.");
  }
  return run;
}
