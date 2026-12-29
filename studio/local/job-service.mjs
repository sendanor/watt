import { serve } from "../site/worker/service.mjs";
import { localJobs } from "./jobs.mjs";

const maxFixtureBytes = 1024;
const endpoints = new Set(["/api/studio", "/mcp", "/api/mcp"]);

function valid(command) {
  if (command.kind === "start") return Number.isSafeInteger(command.revision) && command.revision >= 0;
  return (command.kind === "status" || command.kind === "cancel") &&
    typeof command.jobId === "string" && /^[0-9a-f]{64}$/.test(command.jobId);
}

function reply(path, id, result) {
  if (path === "/api/studio") {
    return result ? Response.json(result) : Response.json({ error: "Local job unavailable." }, { status: 404 });
  }
  return Response.json(result
    ? { jsonrpc: "2.0", id, result: { content: [{ type: "text", text: JSON.stringify(result) }],
      structuredContent: result, isError: result.status === "failed" } }
    : { jsonrpc: "2.0", id, error: { code: -32001, message: "Local job unavailable." } });
}

// A fixture adapter selects a typed operation from a complete, bounded body.
// Normal Studio requests still go to the shared service. The production
// listener does not configure this adapter.
export function localJobService(context) {
  const { jobAdapter, service = serve } = context;
  const jobs = localJobs(context);

  async function start(request, revision) {
    let open = true;
    let admission;
    let keep = false;
    const scoped = {
      start(candidate, options) {
        if (!open || admission || candidate !== request || options.revision !== revision ||
            options.writesWorkspace !== false) return null;
        // Only the registry may issue the ID and pin the authenticated
        // owner's head. The adapter supplies supervision, never authority.
        admission = jobs.start(request, { revision, writesWorkspace: false,
          stopAndReap: options.stopAndReap, canPublish: options.canPublish });
        return admission;
      },
    };
    try {
      const handle = await jobAdapter.start(scoped, request, revision);
      open = false;
      const job = await admission;
      if (!job || handle?.jobId !== job.jobId) return null;
      const result = await jobs.status(request, job.jobId);
      keep = result !== null;
      return result;
    } finally {
      open = false;
      if (admission && !keep) {
        const job = await admission;
        if (job) await job.cancel();
      }
    }
  }

  return async (request, env, modules, identity) => {
    const path = new URL(request.url).pathname;
    const length = request.headers.get("content-length") ?? "";
    if (request.method !== "POST" || !endpoints.has(path) || request.headers.has("transfer-encoding") ||
        !/^[1-9][0-9]{0,3}$/.test(length) || Number(length) > maxFixtureBytes ||
        request.headers.get("content-type")?.split(";")[0] !== "application/json")
      return service(request, env, modules, identity);
    // Node's HTTP parser enforces this Content-Length. Leave the original
    // stream for the shared service when the adapter selects no operation.
    const body = await request.clone().json().catch(() => null);
    const command = body === null ? null : jobAdapter.select(path, body);
    if (!command) return service(request, env, modules, identity);
    const id = typeof body.id === "string" || Number.isSafeInteger(body.id) ? body.id : null;
    if (!valid(command)) return reply(path, id, null);

    const result = command.kind === "start" ? await start(request, command.revision)
      : await jobs[command.kind](request, command.jobId);
    return reply(path, id, result);
  };
}
