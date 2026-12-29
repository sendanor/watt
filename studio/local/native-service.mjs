// The local listener owns both this capability and the job registry.
// Shared Studio code supplies a previously authorized snapshot, never a
// credential, command line or executable selected by a caller.
import { sep } from "node:path";
import { serve } from "../site/worker/service.mjs";
import { closedMain } from "./closed-main.mjs";
import { localJobs } from "./jobs.mjs";
import { NativePreparationTimeout, nativeRunAdapter, nativeRunResult } from "./native.mjs";
import { supervisedAdapter } from "./supervisor.mjs";
import { privateDirectory } from "./ui/paths.mjs";

function overlaps(a, b) {
  return a === b || a.startsWith(b + sep) || b.startsWith(a + sep);
}

export function nativeService(context) {
  const { nativeConfig: config, wattSha256, stage, dir } = context;
  const scratch = privateDirectory(config.scratch);
  if (!stage || !dir || overlaps(scratch, stage) || overlaps(scratch, dir) ||
      overlaps(scratch, config.executable) || overlaps(stage, config.executable) || overlaps(dir, config.executable))
    throw Error("Keep the native executable, scratch, stage and state separate");
  const adapter = supervisedAdapter(nativeRunAdapter({ ...config, stageSha256: wattSha256 }));
  const { active, retained } = config;
  if (![active, retained].every(n => Number.isSafeInteger(n) && n > 0))
    throw Error("Set explicit active and retained job limits");
  let jobs, origin;

  // A listener has one origin and one global reservation count, across
  // sessions and grants. Rebinding the same object cannot reset either.
  function service(request, env, modules, identity) {
    const current = new URL(request.url).origin;
    if (!jobs) {
      origin = current;
      jobs = localJobs({ ...context, origin }, { active, retained });
    }
    if (origin !== current) throw Error("Unexpected native service origin");
    const run = async (owner, revision, stamp, bytes) => {
      const sealed = Uint8Array.from(bytes);
      if (!closedMain(sealed)) return null;

      // A failure after selecting the profile must never result in a
      // second execution in the interpreter. Keep all host details private.
      let executionProfile = adapter.profile;
      try {
        const scope = {
          start(candidate, options, pin) {
            if (candidate !== request || pin !== stamp || options.revision !== revision ||
                options.writesWorkspace !== false) return null;
            return jobs.start(request, { ...options, expectedOwner: owner }, stamp);
          },
        };
        const job = await adapter.start(scope, request, revision, sealed, stamp);
        if (job) {
          executionProfile = { ...executionProfile, fuel: job.fuel };
          // The supervisor releases the result only after exit and close.
          // The registry checks the credential and head before success.
          return { ...nativeRunResult(await job.result), executionProfile };
        }
      } catch (error) {
        if (error instanceof NativePreparationTimeout) {
          const expired = { status: "failed", reason: "deadline_exceeded" };
          return { ...nativeRunResult(expired), executionProfile };
        }
        // Other preparation errors stay private.
      }
      return { ...nativeRunResult(null), executionProfile };
    };
    return serve(request, env, modules, { ...identity, run });
  }
  return Object.freeze({ service, shutdown: adapter.shutdown });
}
