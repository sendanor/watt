// Operator setup only. Use an audited, non-spawning C0 at a stable local
// installation. Path checks cannot sandbox a hostile operator or root.
import { constants as buffers } from "node:buffer";
import { createHash } from "node:crypto";
import { closeSync, constants, fstatSync, lstatSync, mkdtempSync, openSync,
  readSync, rmdirSync, unlinkSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { localSupervisor } from "./supervisor.mjs";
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

// Only the operator supplies these settings. The caller supplies approved
// fixture bytes separately from the request used for job authorization.
export function createNativeRunner({ executable, sha256, scratch, inputBytes, timeoutMs, outputBytes }) {
  const bounded = n => Number.isSafeInteger(n) && n > 0 && n <= buffers.MAX_LENGTH;
  if (!isAbsolute(scratch) || !bounded(inputBytes) || !bounded(outputBytes) ||
      !Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 0x7fffffff)
    throw Error("Invalid native limits");
  const unchanged = pin(executable, sha256);
  const root = privateDirectory(scratch);

  return async function nativeRun(scope, request, revision, sealedBytes) {
    const deadline = performance.now() + timeoutMs;
    const wasm = snapshot(sealedBytes, inputBytes);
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
      if (remaining < 1) throw Error("Native preparation exceeded deadline");
      const run = localSupervisor({
        executable, cwd, args: ["run", "./input.wasm"], ticket: null, writesWorkspace: false,
        timeoutMs: remaining, outputBytes,
        inspect(out, err) {
          // The supervisor calls this only after exit and both pipe closures.
          cleanup();
          const value = Number(out.toString());
          return unchanged() && !err.length && value === (value | 0) && out.equals(Buffer.from(value + "\n"));
        },
      });
      handle = await run({
        start(req, options) {
          return scope.start(req, { ...options, async stopAndReap(id) {
            if (await options.stopAndReap(id) !== true) return false;
            cleanup();
            return true;
          } });
        },
      }, request, revision);
      return handle;
    } finally {
      // Denied admission and setup failures have no worker to reap.
      if (!handle) cleanup();
    }
  };
}
