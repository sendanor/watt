// Local-only Node server for the existing Studio service. No Cloudflare
// binding, Sites credentials or second browser-side execution engine.
import { createServer } from "node:http";
import { Readable } from "node:stream";
import { mkdirSync, lstatSync, realpathSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { dirname, resolve, join, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";
import evidence from "../../scripts/mcp/evidence.cjs";
import { d1, openDatabase } from "./database.mjs";
import { initOwner, localAuth } from "./auth.mjs";
import { localHandler } from "./handler.mjs";
import { localJobService } from "./job-service.mjs";
import { readNativeConfig } from "./native-config.mjs";
import { nativeService } from "./native-service.mjs";
import { privateDirectory, privateFile, readPrivateFile, secureAncestors } from "./ui/paths.mjs";
import { checkInputs, inventory, sameInventory, sha, stageFile } from "./ui/integrity.mjs";
import { hostPolicy, runtimeExports } from "../site/worker/policy.mjs";
// TODO WATT-133 Gate native local execution on host controls and the fixed-memory worker proof.
const root = fileURLToPath(new URL("../../", import.meta.url));
const migrations = join(root, "studio/site/drizzle");
const names = ["compiler", "runtime", "ask", "watt", "tools", "source", "library", "measure", "editor"];
function databaseFiles(dir) {
  const path = privateFile(join(dir, "studio.sqlite"));
  for (const suffix of ["-wal", "-shm", "-journal"]) {
    const file = path.file + suffix;
    // lstat also detects dangling symlinks; existsSync alone would not.
    try { privateFile(file); }
    catch (error) { if (error.code !== "ENOENT") throw error; }
  }
  return path;
}

export function cleanCheckout(path) {
  const git = (...args) => execFileSync("git", ["-C", path, ...args], { encoding: "utf8" });
  if (git("status", "--porcelain", "--untracked-files=all"))
    throw Error("Serve from a clean matching Git checkout");
  if (git("ls-files", "-v").trimEnd().split("\n").some(line => !line.startsWith("H ")))
    throw Error("Serve from ordinary tracked files");
  return git("rev-parse", "HEAD").trim();
}

export function initialize(path) {
  const dir = resolve(path);
  secureAncestors(dirname(dir));
  mkdirSync(dir, { mode: 0o700 }); // Refuse to overwrite any existing state.
  privateDirectory(dir);
  const key = randomBytes(32).toString("hex");
  writeFileSync(join(dir, "settings.key"), key, { flag: "wx", mode: 0o600 });
  const dbPath = join(dir, "studio.sqlite");
  writeFileSync(dbPath, "", { flag: "wx", mode: 0o600 });
  const database = openDatabase(dbPath, migrations);
  try { return initOwner(database); }
  finally { database.close(); }
}

export function openState(path) {
  const dir = privateDirectory(resolve(path));
  const key = readPrivateFile(join(dir, "settings.key")).toString("utf8");
  if (!/^[0-9a-f]{64}$/.test(key)) throw Error("Invalid local settings key");
  const before = databaseFiles(dir);
  const database = openDatabase(before.file, migrations);
  try {
    const after = databaseFiles(dir);
    if (before.info.dev !== after.info.dev || before.info.ino !== after.info.ino)
      throw Error("Local database file changed");
    return { dir, database, auth: localAuth(database), env: { DB: d1(database), WATT_SETTINGS_KEY: key } };
  } catch (error) {
    database.close();
    throw error;
  }
}

export function loadStage(path, revision = cleanCheckout(root)) {
  const dir = privateDirectory(resolve(path));
  const source = readPrivateFile(join(dir, "local-stage.json"));
  const manifest = JSON.parse(source);
  if (manifest.version !== 2 || manifest.revision !== revision) throw Error("Stage and server source revisions differ");
  checkInputs(dir, manifest);
  const modules = { reviewFindings: evidence.reviewFindings };
  const expected = [...names.map(name => "worker/" + name + ".wasm"), "public/library.json"];
  const files = Object.keys(manifest.files ?? {});
  if (files.length !== expected.length || expected.some(name => !files.includes(name))) throw Error("Incomplete local stage");
  for (const name of names) {
    const file = "worker/" + name + ".wasm";
    const bytes = stageFile(join(dir, file));
    if (sha(bytes) !== manifest.files[file]) throw Error("Staged module digest mismatch");
    modules[name] = new WebAssembly.Module(bytes);
    if (["compiler", "editor", "source"].includes(name)) modules[name + "Bytes"] = bytes;
  }
  const catalog = stageFile(join(dir, "public/library.json"));
  if (sha(catalog) !== manifest.files["public/library.json"]) throw Error("Staged catalog digest mismatch");
  modules.catalog = catalog.toString("utf8").trimEnd();
  if (!lstatSync(join(dir, "dist")).isDirectory()) throw Error("Build the local UI in this stage");
  const publicRoot = realpathSync(join(dir, "dist"));
  const receipt = JSON.parse(readPrivateFile(join(dir, "local-ui.json")));
  const assets = inventory(publicRoot);
  if (publicRoot !== join(dir, "dist") || receipt.version !== 1 || receipt.revision !== revision ||
      receipt.stage_sha256 !== sha(source) || !sameInventory(assets, receipt.files) ||
      !Object.hasOwn(assets, "index.html") ||
      assets["library.json"]?.sha256 !== manifest.files["public/library.json"])
    throw Error("Local UI receipt, inventory or catalog mismatch");
  // Only serve the verified asset set and validate bytes again on read.
  return { modules, publicRoot, stage: dir, assets, wattSha256: manifest.watt_sha256 };
}

// Bridge Node HTTP streams to Fetch Request/Response without reading an
// unbounded body. The shared service already enforces encoded byte limits.
export function listener(context) {
  const { jobAdapter } = context;
  if (jobAdapter && (typeof jobAdapter.select !== "function" || typeof jobAdapter.start !== "function"))
    throw Error("Invalid local job fixture adapter");
  if (context.nativeConfig !== undefined && (jobAdapter || context.service))
    throw Error("Select only one local execution adapter");
  const native = context.nativeConfig === undefined ? undefined : nativeService(context);
  let jobOrigin, jobService;
  const server = createServer({ maxHeaderSize: 16384, requestTimeout: 30_000 }, async (incoming, outgoing) => {
    try {
      const host = "127.0.0.1:" + incoming.socket.localPort;
      const hosts = incoming.rawHeaders.filter((value, i) => i % 2 === 0 && value.toLowerCase() === "host");
      if (incoming.headers.host !== host || hosts.length !== 1 ||
          !incoming.url?.startsWith("/") || incoming.url.startsWith("//") || incoming.url.includes("\\")) {
        outgoing.writeHead(403, { "Cache-Control": "no-store" }).end("Invalid local request");
        return;
      }
      const origin = "http://" + host;
      const controller = new AbortController();
      outgoing.once("close", () => {
        if (!outgoing.writableFinished) controller.abort();
      });
      const options = { method: incoming.method, headers: incoming.headers, signal: controller.signal };
      if (!["GET", "HEAD"].includes(incoming.method)) {
        options.body = Readable.toWeb(incoming);
        options.duplex = "half";
      }
      const request = new Request(origin + incoming.url, options);
      const { DB } = context.env;
      const env = {
        ...context.env,
        DB: { ...DB, batch: statements => DB.batch(statements, request.signal) },
      };
      if (jobAdapter && jobOrigin !== origin) {
        jobService = localJobService({ ...context, origin });
        jobOrigin = origin;
      }
      const response = await localHandler({ ...context, env, origin,
        service: native?.service ?? jobService ?? context.service })(request);
      if (outgoing.destroyed) {
        await response.body?.cancel();
        return;
      }
      outgoing.writeHead(response.status, Object.fromEntries(response.headers));
      if (response.body) {
        const stream = Readable.fromWeb(response.body);
        outgoing.on("close", () => stream.destroy());
        stream.on("error", () => outgoing.destroy());
        stream.pipe(outgoing);
      } else outgoing.end();
    } catch {
      if (!outgoing.headersSent) outgoing.writeHead(400, { "Cache-Control": "no-store" }).end("Invalid local request");
      else outgoing.destroy();
    }
  });
  server.shutdownJobs = () => native?.shutdown() ?? Promise.resolve(true);
  return server;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.umask(0o077);
  const args = process.argv.slice(2);
  const [command, statePath, stagePath, rawPort = "8787", option, file] = args;
  const native = args.length === 6 && option === "--native-config" && file;
  if (command === "init" && statePath && args.length === 2) {
    // The operator owns this terminal. This one-time value is not a server
    // log, URL, environment variable or stored plaintext credential.
    console.log("Save this local sign-in token in your password manager:");
    console.log(initialize(statePath));
  } else if (command === "serve" && statePath && stagePath && (args.length <= 4 || native) &&
             /^[0-9]+$/.test(rawPort) &&
             Number(rawPort) >= 1024 && Number(rawPort) <= 65535) {
    const nativeConfig = native ? readNativeConfig(file) : undefined;
    const revision = cleanCheckout(root);
    const staged = loadStage(stagePath, revision);
    // Validate the one operator setting against the sealed runtime before
    // opening state or listening. Never forward the process environment.
    const bytes = process.env.WATT_STUDIO_PROGRAM_MEMORY_BYTES;
    const grants = bytes === undefined ? {} : { WATT_STUDIO_PROGRAM_MEMORY_BYTES: bytes };
    if (bytes !== undefined) runtimeExports(hostPolicy(staged.modules, grants).runtime);
    const dir = privateDirectory(resolve(statePath));
    if (dir === staged.stage || dir.startsWith(staged.stage + sep) || staged.stage.startsWith(dir + sep))
      throw Error("Keep private state and the stage separate");
    if (revision !== cleanCheckout(root)) throw Error("Local source changed during startup");
    const state = openState(dir);
    try {
      const server = listener({ ...state, ...staged, env: { ...state.env, ...grants }, nativeConfig });
      // Stop new admission and interrupt owned work immediately. The
      // socket may close before the supervisor sees exit and pipe EOF.
      let draining;
      const drain = () => draining ??= server.shutdownJobs();
      const stop = () => {
        if (draining) return;
        drain();
        server.close();
      };
      server.once("close", async () => {
        try {
          if (!await drain()) throw Error();
        } catch {
          console.error("Could not confirm local job teardown");
          process.exitCode = 1;
        } finally {
          state.database.close();
        }
      });
      for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, stop);
      server.listen(Number(rawPort), "127.0.0.1", () => console.log("WATT Studio listening on http://127.0.0.1:" + rawPort));
    } catch (error) {
      state.database.close();
      throw error;
    }
  } else throw Error("Usage: node studio/local/server.mjs init STATE_DIR | serve STATE_DIR LOCAL_STAGE [PORT [--native-config FILE]]");
}
