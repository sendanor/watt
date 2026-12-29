// Operator setup only. Use an audited, non-spawning C0 at a stable local
// installation. Path checks cannot sandbox a hostile operator or root.
import { constants as buffers } from "node:buffer";
import { createHash } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, mkdtempSync, openSync,
  readSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { localSupervisor, nativeFuel } from "./supervisor.mjs";
import { privateDirectory, secureAncestors } from "./ui/paths.mjs";

function pin(executable, sha256) {
  if (typeof executable !== "string" || resolve(executable) !== executable ||
      typeof sha256 !== "string" || !/^[a-f0-9]{64}$/.test(sha256))
    throw Error("Invalid native executable pin");
  const stamp = info => [info.dev, info.ino, info.mode, info.size, info.ctimeNs, info.mtimeNs].join("/");
  function current() {
    secureAncestors(dirname(executable));
    const info = lstatSync(executable, { bigint: true });
    if (!info.isFile() || info.uid !== BigInt(process.geteuid()) ||
        !(info.mode & 0o100n) || (info.mode & 0o6022n))
      throw Error("Unsafe native executable");
    return stamp(info);
  }
  const expected = current();
  const fd = openSync(executable, constants.O_RDONLY | constants.O_NOFOLLOW);
  try {
    const hash = createHash("sha256");
    const chunk = Buffer.alloc(65536);
    if (stamp(fstatSync(fd, { bigint: true })) !== expected) throw Error("Native executable changed");
    for (let n; (n = readSync(fd, chunk)) > 0;) hash.update(chunk.subarray(0, n));
    if (hash.digest("hex") !== sha256 || current() !== expected) throw Error("Native executable changed");
  } finally { closeSync(fd); }
  return () => current() === expected;
}

// Validate, never instantiate, the host's immutable fixture in Node. Only
// custom, type, function, export and code sections can reach the native CLI.
// The C0 pure run validates the main signature. No memory, imports or start.
function snapshot(bytes, limit) {
  if (!(bytes instanceof Uint8Array) || !(bytes.buffer instanceof ArrayBuffer) || bytes.byteLength > limit)
    throw Error("Invalid native input");
  const wasm = Buffer.from(bytes);
  if (!WebAssembly.validate(wasm)) throw Error("Invalid native module");
  let offset = 8, main = false;
  function u32() {
    let n = 0, scale = 1, b;
    do {
      b = wasm[offset++];
      n += (b & 127) * scale;
      scale *= 128;
    } while (b & 128);
    return n;
  }
  while (offset < wasm.length) {
    const id = wasm[offset++];
    const size = u32();
    const next = offset + size;
    if (![0, 1, 3, 7, 10].includes(id)) throw Error("Unsupported native module section");
    if (id === 7) main = u32() === 1 && u32() === 4 && wasm.toString("utf8", offset, offset + 4) === "main" &&
      wasm[offset + 4] === 0;
    offset = next;
  }
  if (!main) throw Error("Expected one native main export");
  return wasm;
}

// Match only the pinned CLI's pure-run diagnostics, including its fixed
// prefix. Custom section names in a backtrace cannot supply the fuel error.
function classifyFailure(bytes, fuel) {
  const suffix = "\nTry 'watt run --help' for usage and an example.\n";
  const text = bytes.toString("utf8");
  if (text === "error: all fuel consumed by WebAssembly (fuel limit " + fuel +
      ", set WATT_RUN_FUEL on the host)" + suffix) return "fuel_exhausted";
  if (text.startsWith("error: execution failed: error while executing at wasm backtrace:\n") &&
      text.includes(": wasm trap: ") && text.endsWith(suffix)) return "wasm_trap";
  return "native_failed";
}

function canonicalI32(output) {
  if (typeof output !== "string" || output.length > 12) return false;
  const value = Number(output);
  return value === (value | 0) && output === value + "\n";
}

// Convert a terminal receipt only. Never return worker text, paths, job
// identifiers or private failure details through the public Studio API.
export function nativeRunResult(receipt) {
  if (receipt?.status === "succeeded" && canonicalI32(receipt.output))
    return { passed: true, output: receipt.output.slice(0, -1) };
  const failure = (errorCode, message) => ({ passed: false, errorCode, output: "Error: " + message });
  if (receipt?.status === "cancelled") return failure("cancelled", "Execution cancelled");
  if (receipt?.status === "failed") {
    if (receipt.reason === "wasm_trap") return failure("wasm_trap", "WebAssembly trap");
    if (receipt.reason === "fuel_exhausted") return failure("fuel_exhausted", "Fuel exhausted");
    if (receipt.reason === "deadline_exceeded") return failure("timeout", "Execution deadline exceeded");
  }
  return failure("host_error", "Native execution failed");
}

// Keep the fixture protocol and its original generic failure receipts.
export function createNativeRunner(options) {
  return runner(options);
}

// Only local operator setup may create this adapter. stageSha256 is the
// sealed stage's watt_sha256, never a value taken from the incoming request.
export function nativeRunAdapter(options) {
  if (options?.enabled !== true) throw Error("Native execution is not enabled");
  const { sha256, stageSha256 } = options;
  if (typeof sha256 !== "string" || sha256 !== stageSha256)
    throw Error("Native executable does not match the sealed stage");
  const fuel = nativeFuel(options.fuel);
  const profile = Object.freeze({ engine: "Wasmtime", version: "48.0.12", fuel, unit: "Wasmtime fuel" });
  return Object.freeze({ profile, start: runner(options, fuel) });
}

// Only the operator supplies these settings. The caller supplies approved
// bytes separately from the request used for job authorization.
export class NativePreparationTimeout extends Error {}

function runner({ executable, sha256, scratch, inputBytes, timeoutMs, outputBytes }, fuel) {
  const bounded = n => Number.isSafeInteger(n) && n > 0 && n <= buffers.MAX_LENGTH;
  if (!isAbsolute(scratch) || !bounded(inputBytes) || !bounded(outputBytes) ||
      !Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 0x7fffffff)
    throw Error("Invalid native limits");
  const unchanged = pin(executable, sha256);
  const root = privateDirectory(scratch);
  // The shared invoke also counts the four UTF-8 bytes of "main".
  const limit = fuel === undefined ? inputBytes : Math.min(inputBytes, 1048576 - 4);

  return async function nativeRun(scope, request, revision, sealedBytes, stamp) {
    const deadline = performance.now() + timeoutMs;
    const wasm = snapshot(sealedBytes, limit);
    if (!unchanged()) throw Error("Native executable changed");
    const cwd = mkdtempSync(join(privateDirectory(root), "run-"));
    const input = join(cwd, "input.wasm");
    let staged = false, cleaned = false, handle;
    function cleanup() {
      if (staged) { unlinkSync(input); staged = false; }
      if (!cleaned) { rmdirSync(cwd); cleaned = true; }
    }
    try {
      const fd = openSync(input, "wx", 0o400);
      staged = true;
      try { writeFileSync(fd, wasm); } finally { closeSync(fd); }
      const remaining = Math.floor(deadline - performance.now());
      if (remaining < 1) throw new NativePreparationTimeout("Native preparation exceeded deadline");
      const run = localSupervisor({
        executable, cwd, args: ["run", "./input.wasm"], ticket: null, writesWorkspace: false,
        timeoutMs: remaining, outputBytes, fuel, beforeSpawn: unchanged,
        classifyFailure: fuel === undefined ? undefined : (bytes, limit) =>
          unchanged() ? classifyFailure(bytes, limit) : "native_failed",
        inspect(out, err) {
          // The supervisor calls this only after exit and both pipe closures.
          cleanup();
          return unchanged() && !err.length && canonicalI32(out.toString("utf8"));
        },
      });
      handle = await run({
        start(req, options) {
          async function stopAndReap(id) {
            if (await options.stopAndReap(id) !== true) return false;
            cleanup();
            return true;
          }
          const admission = { ...options, stopAndReap };
          return fuel === undefined ? scope.start(req, admission) : scope.start(req, admission, stamp);
        },
      }, request, revision);
      return handle;
    } finally {
      // Denied admission and setup failures have no worker to reap.
      if (!handle) cleanup();
    }
  };
}
