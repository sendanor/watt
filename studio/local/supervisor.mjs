// Local host only. The operator fixes an audited, non-spawning leaf and its
// arguments before admission. No job supplies a path, argument or grant.
// A direct child handle cannot prove teardown of orphaned subprocesses.
import { spawn } from "node:child_process";
import { constants } from "node:buffer";
import { isAbsolute } from "node:path";

function hostLimits() {
  const env = { RAYON_NUM_THREADS: "1" };
  for (const key of ["WATT_MEMORY_BYTES", "WATT_TABLE_ELEMENTS", "WATT_RUN_FUEL",
    "WATT_TEST_FUEL", "WATT_COMMAND_FUEL", "WATT_COMMAND_TIMEOUT_MS"]) {
    const value = process.env[key];
    if (value === undefined) continue;
    const n = /^[0-9]+$/.test(value) ? BigInt(value) : 0n;
    if (n === 0n || n >= (1n << 64n) ||
        (key === "WATT_MEMORY_BYTES" && n > (1n << 32n)) ||
        (key === "WATT_TABLE_ELEMENTS" && n >= (1n << 32n)))
      throw Error("Invalid native host limit " + key);
    env[key] = value;
  }
  return env;
}

// Tighten, never widen, the operator's pure-run budget. Capture it at
// setup and check again after admission in case the host lowered it.
export function nativeFuel(fuel, limits = hostLimits()) {
  if (!Number.isInteger(fuel) || fuel < 1 || fuel > 1_000_000)
    throw Error("Invalid native run fuel");
  return Math.min(fuel, Number(limits.WATT_RUN_FUEL ?? fuel));
}

// Wrap the host's trusted adapter once, including runners that construct a
// fresh supervisor for each private directory. No credential or PID lookup
// is needed to stop only this adapter's own admitted jobs. Await shutdown
// before closing the registry's database. False means teardown was uncertain.
export function supervisedAdapter(adapter) {
  const active = new Set();
  let starting = 0, draining, confirmed = true;

  function settled() {
    if (draining && starting === 0 && active.size === 0) draining.resolve(confirmed);
  }

  // Count both launch preparation and in-flight authorization. The latter
  // may settle even after an adapter error has unwound its start call.
  async function enter(action) {
    if (draining) return null;
    starting++;
    try { return await action(); }
    finally { starting--; settled(); }
  }

  return Object.freeze({
    ...(adapter.profile ? { profile: adapter.profile } : {}),
    select: (path, body) => adapter.select(path, body),
    start(scope, ...args) {
      const owned = {
        start: (...admission) => enter(async () => {
          const job = await scope.start(...admission);
          if (!job) return null;
          active.add(job);
          job.result.then(receipt => {
            if (receipt.reason === "teardown_unconfirmed") confirmed = false;
            active.delete(job);
            settled();
          });
          if (draining) job.cancel();
          return job;
        }),
      };
      return enter(() => adapter.start(owned, ...args));
    },
    shutdown() {
      if (!draining) {
        draining = Promise.withResolvers();
        for (const job of active) job.cancel();
        settled();
      }
      return draining.promise;
    },
  });
}

// The one-byte ticket selects a built-in fixture on the trusted leaf.
// A fixed, result-only C0 run instead needs its private cwd and no stdin.
// Its private control pipe stays open through execution. No new public ABI.
// inspect must synchronously verify the exact bounded response after close.
// A result-only job returns verified UTF-8 stdout without a workspace batch.
export function localSupervisor({ executable, args, ticket, cwd, timeoutMs, outputBytes, inspect,
  writesWorkspace = true, fuel, beforeSpawn, classifyFailure }) {
  const c0 = ticket === null;
  if (!isAbsolute(executable) || !Array.isArray(args) || args.some(arg => typeof arg !== "string") ||
      (c0 ? (writesWorkspace || !isAbsolute(cwd) || args.length !== 2 ||
        args[0] !== "run" || args[1] !== "./input.wasm") :
        (cwd !== undefined || !Number.isInteger(ticket) || ticket < 0 || ticket > 255)) ||
      typeof inspect !== "function" ||
      typeof writesWorkspace !== "boolean" ||
      !Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 0x7fffffff ||
      !Number.isSafeInteger(outputBytes) || outputBytes < 1 || outputBytes > constants.MAX_LENGTH)
    throw Error("Invalid native supervisor configuration");
  const argv = [...args];
  const env = hostLimits();
  if (fuel !== undefined) fuel = nativeFuel(fuel, env);
  const budget = Math.min(timeoutMs, Number(env.WATT_COMMAND_TIMEOUT_MS ?? timeoutMs));
  env.WATT_COMMAND_TIMEOUT_MS = String(budget);

  return async function start(jobs, request, revision) {
    const deadline = performance.now() + budget;
    const closed = Promise.withResolvers();
    const progress = Promise.withResolvers();
    const ready = Promise.withResolvers();
    let child, exit, timer, accepted = false;

    async function stopAndReap() {
      if (!exit && child?.pid) {
        try { child.kill("SIGKILL"); }
        catch { child.stdin?.destroy(); } // Ticket-based leaves also watch control EOF.
      }
      // A failed teardown must never be published as a confirmed stop.
      let watchdog;
      try {
        const receipt = await Promise.race([closed.promise,
          new Promise(resolve => { watchdog = setTimeout(() => resolve(null), 1000); })]);
        return receipt?.confirmed === true;
      } finally { clearTimeout(watchdog); }
    }

    function expired() {
      if (performance.now() < deadline) return false;
      job.fail("deadline_exceeded");
      return true;
    }

    const job = await jobs.start(request, { revision, writesWorkspace, stopAndReap,
      canPublish: () => !expired() && accepted });
    if (!job) return null;
    const disconnect = () => { job.cancel(); };
    job.result.then(receipt => {
      clearTimeout(timer);
      request.signal.removeEventListener("abort", disconnect);
      progress.resolve(false);
      ready.resolve(!writesWorkspace && receipt.status === "succeeded");
    });
    function arm() {
      if (expired()) return false;
      timer = setTimeout(arm, Math.ceil(deadline - performance.now()));
      return true;
    }
    function failed() { job.fail("native_failed"); }
    function noChild() {
      closed.resolve({ confirmed: true, pid: null });
    }

    request.signal.addEventListener("abort", disconnect, { once: true });
    if (request.signal.aborted || job.signal.aborted) {
      disconnect();
      noChild();
    } else if (!arm()) {
      noChild();
    } else {
      try {
        if (fuel !== undefined) env.WATT_RUN_FUEL = String(nativeFuel(fuel));
        if (beforeSpawn && beforeSpawn() !== true) throw Error("Native preflight failed");
        if (expired()) noChild();
        else child = spawn(executable, argv, { cwd, stdio: [c0 ? "ignore" : "pipe", "pipe", "pipe"], env, shell: false });
      } catch {
        noChild();
        failed();
      }
    }

    if (child) {
      let remaining = outputBytes;
      const stdout = [], stderr = [];
      function drain(stream, chunks) {
        stream.on("error", failed);
        stream.on("data", bytes => {
          if (job.signal.aborted || expired()) return;
          remaining -= bytes.length;
          if (remaining < 0) { job.fail("output_limit"); return; }
          chunks.push(bytes);
          if (chunks === stdout) progress.resolve(true);
        });
      }
      child.on("error", failed);
      child.once("exit", (code, signal) => { exit = { code, signal }; });
      child.once("close", (code, signal) => {
        // A failed spawn has no PID and no exit. Otherwise require both
        // libuv's exit observation and closure of every configured stream.
        const pid = child.pid ?? null;
        child = undefined;
        const confirmed = pid === null || (exit !== undefined && exit.code === code && exit.signal === signal);
        closed.resolve(Object.freeze({ confirmed, pid, code, signal }));
        progress.resolve(false);
        if (job.signal.aborted || expired()) return;
        if (!confirmed || !exit || signal !== null) return failed();
        try {
          if (code !== 0) {
            if (code === 2 && !stdout.length && classifyFailure)
              return job.fail(classifyFailure(Buffer.concat(stderr), env.WATT_RUN_FUEL));
            return failed();
          }
          const out = Buffer.concat(stdout);
          // Keep the accepted output independent from the inspector's input.
          const output = writesWorkspace ? undefined : new TextDecoder("utf-8", { fatal: true }).decode(out);
          if (inspect(out, Buffer.concat(stderr)) !== true) return job.fail("invalid_result");
          if (job.signal.aborted || expired()) return;
          accepted = true;
          if (writesWorkspace) ready.resolve(true);
          else job.completeResult(output);
        } catch { failed(); }
      });
      drain(child.stdout, stdout);
      drain(child.stderr, stderr);
      if (!c0) {
        child.stdin.on("error", failed);
        if (child.pid) child.stdin.write(Buffer.from([ticket]));
      }
    }

    // Private evidence for the host. A progress marker is never a verdict.
    return Object.freeze({ jobId: job.jobId, signal: job.signal, result: job.result, pid: child?.pid ?? null,
      ...(fuel !== undefined && { fuel: Number(env.WATT_RUN_FUEL ?? fuel) }),
      progress: progress.promise, closed: closed.promise, ready: ready.promise });
  };
}
