import { createHash, randomBytes } from "node:crypto";
import { authenticate } from "../site/worker/access.mjs";
import { nativeJob } from "./job.mjs";

const hash = text => createHash("sha256").update(text).digest("hex");

function workspacePin(head, owner) {
  const row = head.get(owner);
  if (!row) return Object.freeze({ revision: 0, identity: "initial" });
  if (row.layout === 2 && typeof row.stamp !== "string") throw Error("Invalid workspace stamp");
  const identity = row.layout === 2 ? "stamp:" + row.stamp : "legacy:" + hash(row.legacy);
  return Object.freeze({ revision: row.revision, identity });
}

function sameActor(start, current, writesWorkspace) {
  return current && current.owner === start.owner && current.kind === start.kind &&
    current.key === start.key && current.grantId === start.grantId && (!writesWorkspace || current.writable);
}

// Internal entry point for a future local job handler. Requests come from
// the local ingress. Neither a request body nor an identity header can
// choose the starting principal, snapshot or job identifier.
export function localJobs({ origin, auth, database, env: { DB } }) {
  const jobs = new Map();
  // Indexed disks keep the head apart from file and artifact payloads.
  const head = database.prepare(`SELECT revision,
    json_extract(files, '$.layout') AS layout,
    json_extract(files, '$.stamp') AS stamp,
    CASE WHEN json_extract(files, '$.layout') IS NOT 2 THEN files END AS legacy
    FROM disks WHERE owner=?`);
  const grantAt = database.prepare(`SELECT id,owner,writable FROM grants
    WHERE digest=? AND expires>? AND challenge IS NULL AND audience=?`);
  const sessionAt = database.prepare("SELECT expires FROM watt_local_sessions WHERE digest=? AND audience=?");
  const liveGrant = key => grantAt.get(key, Date.now(), origin + "/api/mcp");

  function matchesHead(record) {
    const current = workspacePin(head, record.start.owner);
    return current.revision === record.snapshot.revision && current.identity === record.snapshot.identity;
  }

  function credentialIsLive(start, writesWorkspace) {
    if (start.kind === "session") return sessionAt.get(start.key, origin)?.expires > Date.now();
    const grant = liveGrant(start.key);
    return grant?.id === start.grantId && grant.owner === start.owner && (!writesWorkspace || grant.writable === 1);
  }

  async function actor(request) {
    const url = new URL(request.url);
    const headers = request.headers;
    const browser = url.pathname === "/api/studio";
    const bearer = url.pathname === "/api/mcp";
    const suppliedOrigin = headers.get("origin");
    if (url.origin !== origin || headers.get("host") !== url.host || request.method !== "POST" ||
        headers.get("sec-fetch-site") === "cross-site" || (!browser && !bearer && url.pathname !== "/mcp") ||
        (suppliedOrigin && suppliedOrigin !== origin)) return null;

    if (bearer) {
      const header = headers.get("authorization");
      const grant = await authenticate(DB, header, origin + "/api/mcp");
      if (!grant) return null;
      const key = hash(header.slice(7));
      const live = liveGrant(key);
      // Keep the credential digest and the grant ID, never the bearer.
      if (!live || live.owner !== grant.owner) return null;
      return { kind: "grant", owner: live.owner, key, grantId: live.id, writable: live.writable === 1 };
    }
    const session = auth.session(headers, origin);
    if (!session || (browser && (suppliedOrigin !== origin || headers.get("x-watt-studio") !== "1" ||
        headers.get("x-watt-profile") !== hash("profile:" + session.owner)))) return null;
    return { kind: "session", owner: session.owner, key: session.hash, writable: true };
  }

  async function authorized(request, id) {
    const current = await actor(request);
    const record = jobs.get(id);
    return record && sameActor(record.start, current, record.writesWorkspace) ? record : null;
  }

  return {
    async start(request, { revision, writesWorkspace = false, stopAndReap, canPublish }) {
      const start = await actor(request);
      if (!start || (writesWorkspace && !start.writable)) return null;
      const snapshot = workspacePin(head, start.owner);
      if (revision !== snapshot.revision) return null;
      let jobId;
      do { jobId = randomBytes(32).toString("hex"); } while (jobs.has(jobId));
      if (writesWorkspace && typeof canPublish !== "function") throw Error("Missing native publication guard");
      const job = nativeJob(jobId, stopAndReap, canPublish);
      const record = { start, snapshot, writesWorkspace, job };
      jobs.set(jobId, record);
      // Only the trusted caller receives these control handles. Public
      // cancellation still goes through authorized() for this exact actor.
      function completeResult(output) {
        if (job.status().status !== "pending") return job.result;
        if (!credentialIsLive(start, false)) return job.fail("authorization_changed");
        if (!matchesHead(record)) return job.fail("stale_workspace");
        return job.completeResult(snapshot.revision, output);
      }
      return Object.freeze({ jobId, owner: start.owner, snapshot, signal: job.signal, result: job.result,
        cancel: job.cancel, fail: job.fail, completeResult: writesWorkspace ? undefined : completeResult });
    },
    async status(request, id) {
      return (await authorized(request, id))?.job.status() ?? null;
    },
    async cancel(request, id) {
      return (await authorized(request, id))?.job.cancel() ?? null;
    },
    async publication(request, id) {
      const record = await authorized(request, id);
      if (!record?.writesWorkspace) return null;
      const { snapshot, job, start } = record;
      if (!matchesHead(record)) return null;
      return Object.freeze({
        snapshot,
        signal: job.signal,
        // The D1 adapter calls this guard immediately before synchronous
        // SQLite publication, after any asynchronous staging or authorization.
        publish: transact => job.publishWorkspace(snapshot.revision, () => {
          if (!credentialIsLive(start, true)) throw Error("Starting job credential is no longer authorized");
          if (!matchesHead(record)) throw Error("Workspace snapshot changed before publication");
          return transact();
        }),
      });
    },
  };
}
